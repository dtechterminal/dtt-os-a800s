// SPDX-License-Identifier: GPL-2.0
/*
 * dtt_i2c_sleep: the motion sensor's I2C reads sleep instead of spinning.
 *
 * The stock ms_i2c_xfer starts the controller's DMA and then loops on its "done" bit. At the
 * 100 kHz of bus 2 that is about 1 ms of CPU for each of the 32 samples a second. This module
 * takes over one kind of transfer, a one-byte write and a read of up to 32 bytes at address
 * 0x4c on bus 2, does the same register steps and sleeps while the bus works. Every other
 * transfer goes to ms_i2c_xfer untouched, the power chip's (0x30) above all. A transfer that
 * goes wrong in any way is done again by ms_i2c_xfer; after five of them the stock algorithm
 * is put back for good.
 *
 * The steps are those of the stock 4.9.84 kernel of the A800S, read from its disassembly
 * (README.md has the list). Every function here that touches the controller runs with the
 * adapter's bus lock held, by i2c_transfer or by init and exit.
 *
 * Copyright (C) 2026 the DTT OS authors
 */
#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/bug.h>
#include <linux/delay.h>
#include <linux/dma-mapping.h>
#include <linux/hrtimer.h>
#include <linux/i2c.h>
#include <linux/io.h>
#include <linux/ktime.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/preempt.h>
#include <linux/slab.h>
#include <linux/string.h>

#define BUS		2
#define CHIP		0x4c
#define MAX_READ	32
#define MAX_FALLBACKS	5
#define US_PER_BIT	10	/* 12 MHz / (55 + 57 + 8) */
#define TIMEOUT_MS	20
#define STOP_US		100
#ifndef DTT_REG_PHYS		/* test/run.sh has its controller elsewhere */
#define DTT_REG_PHYS	0x1f223400
#endif

/* Byte offsets as the stock driver counts them; 16 bits of each 32-bit word are used. */
#define R_CTRL		0x00
#define  CTRL_RESET	0x01
#define  CTRL_DMA	0x02
#define R_STOP		0x03	/* bit 0 */
#define R_NACK		0x05	/* bit 0: the last byte was not acknowledged */
#define R_INT		0x08	/* bit 0, write 1 to clear */
#define R_STATE		0x0a	/* bits 0-4, 0 = idle */
#define R_DMA_EN	0x20	/* bit 0 */
#define R_DMA_CTRL	0x40
#define  DMA_RESET	0x02
#define  DMA_MIU_RESET	0x08
#define R_DMA_ADDR	0x42	/* and 0x44: buffer, as an address in the memory controller */
#define R_DMA_MODE	0x46
#define  MODE_NO_STOP	0x20
#define  MODE_READ	0x40
#define  MODE_IRQ	0x80
#define R_DMA_DONE	0x48	/* bit 0, write 1 to clear */
#define R_DMA_CMD	0x4a	/* up to 8 bytes to write */
#define R_DMA_CMD_LEN	0x52
#define R_DMA_LEN	0x54	/* and 0x56: bytes to read */
#define R_DMA_SLAVE	0x5c	/* 7-bit address */
#define R_DMA_START	0x5e	/* bit 0 */
#define R_DMA_60	0x60	/* the stock sets 0x90 with every buffer address */

/* Exports of the stock kernel that no kernel.org header has. */
extern int ms_i2c_xfer(struct i2c_adapter *adap, struct i2c_msg *msgs, int num);
extern u64 Chip_Phys_to_MIU(u64 phys);

static struct i2c_adapter *bus;
static const struct i2c_algorithm *stock_algo;
static struct i2c_algorithm *sleep_algo;
static void __iomem *regs;
static u8 *buf;
static dma_addr_t buf_phys;
static u32 buf_miu;

/* /sys/module/dtt_i2c_sleep/parameters/, written under the bus lock, reset by init. */
static unsigned int transfers, passed, fallbacks, polls;
module_param(transfers, uint, 0444);
MODULE_PARM_DESC(transfers, "count: transfers done here");
module_param(passed, uint, 0444);
MODULE_PARM_DESC(passed, "count: transfers of other kinds, passed to the stock function");
module_param(fallbacks, uint, 0444);
MODULE_PARM_DESC(fallbacks, "count: transfers that went wrong here and were done again by the stock function");
module_param(polls, uint, 0444);
MODULE_PARM_DESC(polls, "count: extra waits because a transfer took longer than calculated");

/*
 * The access widths of the stock driver: 32-bit reads, byte writes, and 32-bit writes for a
 * whole register. No barriers, as there: this is device memory, in order by itself.
 */
static u8 rd8(unsigned int r)
{
	return readl_relaxed(regs + ((r & ~1) << 1)) >> ((r & 1) * 8);
}

static void wr8(unsigned int r, u8 v)
{
	writeb_relaxed(v, regs + ((r & ~1) << 1) + (r & 1));
}

static void wr16(unsigned int r, u16 v)
{
	writel_relaxed(v, regs + (r << 1));
}

static void set(unsigned int r, u8 mask)
{
	wr8(r, rd8(r) | mask);
}

static void clear(unsigned int r, u8 mask)
{
	wr8(r, rd8(r) & ~mask);
}

static void reset_controller(void)
{
	set(R_CTRL, CTRL_RESET);
	udelay(1);
	clear(R_CTRL, CTRL_RESET);
	udelay(1);
}

static void reset_dma(void)
{
	set(R_DMA_CTRL, DMA_RESET);
	clear(R_DMA_CTRL, DMA_RESET);
	set(R_DMA_CTRL, DMA_MIU_RESET);
	clear(R_DMA_CTRL, DMA_MIU_RESET);
	set(R_DMA_DONE, 1);
}

static void set_slave(void)
{
	rd8(R_DMA_SLAVE + 1);	/* the stock reads it and drops the value */
	wr16(R_DMA_SLAVE, CHIP);
}

/* Starts what the registers describe and sleeps until it is done. bytes: with the address. */
static int run(bool read, unsigned int bytes)
{
	unsigned int us = (9 * bytes + 2) * US_PER_BIT;	/* and start and stop */
	ktime_t end;

	reset_dma();
	if (read)
		set(R_DMA_MODE, MODE_READ);
	else
		clear(R_DMA_MODE, MODE_READ);
	set(R_DMA_START, 1);

	end = ktime_add_ms(ktime_get(), TIMEOUT_MS);
	usleep_range(us, us + 30);
	for (;;) {
		/* The clock first: a late wake-up must not look like a timeout. */
		bool late = ktime_after(ktime_get(), end);

		if (rd8(R_DMA_DONE) & 1)
			break;
		if (late)
			return -ETIMEDOUT;
		polls++;
		usleep_range(10, 20);
	}
	set(R_DMA_DONE, 1);
	return rd8(R_NACK) & 1 ? -ENXIO : 0;
}

static int stop(void)
{
	int i, err = -EBUSY;

	set(R_STOP, 1);
	for (i = 0; i < STOP_US; i++) {
		if (!(rd8(R_STATE) & 0x1f) || (rd8(R_INT) & 1)) {
			err = 0;
			break;
		}
		udelay(1);
	}
	set(R_INT, 1);
	return err;
}

static int sleep_read(u8 reg, u8 *to, u16 len)
{
	int err;

	reset_controller();

	/* The register number, with a stop after it: the stock does not use a repeated start. */
	clear(R_DMA_MODE, MODE_NO_STOP);
	set_slave();
	wr8(R_DMA_CMD, reg);
	wr8(R_DMA_CMD_LEN, 1);
	wr16(R_DMA_LEN, 0);
	wr16(R_DMA_LEN + 2, 0);
	err = run(false, 2);
	if (err)
		return err;

	clear(R_DMA_MODE, MODE_NO_STOP);
	clear(R_DMA_MODE, MODE_NO_STOP);	/* two functions of the stock driver do it */
	set_slave();
	wr8(R_DMA_CMD_LEN, 0);
	wr16(R_DMA_LEN, len);
	wr16(R_DMA_LEN + 2, 0);
	set(R_DMA_60, 0x90);
	wr16(R_DMA_ADDR, buf_miu);
	wr16(R_DMA_ADDR + 2, buf_miu >> 16);
	err = run(true, 1 + len);
	if (err)
		return err;

	err = stop();
	if (err)
		return err;
	dma_rmb();
	memcpy(to, buf, len);
	return 0;
}

static bool is_ours(struct i2c_adapter *adap, const struct i2c_msg *m, int num)
{
	return adap == bus && num == 2 &&
	       m[0].addr == CHIP && !m[0].flags && m[0].len == 1 && m[0].buf &&
	       m[1].addr == CHIP && m[1].flags == I2C_M_RD &&
	       m[1].len >= 1 && m[1].len <= MAX_READ && m[1].buf;
}

static int dtt_i2c_xfer(struct i2c_adapter *adap, struct i2c_msg *msgs, int num)
{
	int err;

	if (!is_ours(adap, msgs, num) || in_atomic() || irqs_disabled()) {
		passed++;
		return ms_i2c_xfer(adap, msgs, num);
	}
	err = sleep_read(msgs[0].buf[0], msgs[1].buf, msgs[1].len);
	if (!err) {
		transfers++;
		return num;
	}
	/* Stop a DMA that may still run into our buffer, then let the stock driver do it all. */
	reset_controller();
	reset_dma();
	fallbacks++;
	if (fallbacks >= MAX_FALLBACKS) {
		WRITE_ONCE(adap->algo, stock_algo);
		pr_warn("transfer failed (%d), %u times now: the stock driver has the bus again\n",
			err, fallbacks);
	} else {
		pr_warn("transfer failed (%d), done again by the stock driver\n", err);
	}
	return ms_i2c_xfer(adap, msgs, num);
}

/* The layouts of the stock kernel, from its disassembly (README.md). */
static void __init check_layouts(void)
{
	BUILD_BUG_ON(offsetof(struct i2c_algorithm, master_xfer) != 0);
	BUILD_BUG_ON(offsetof(struct i2c_algorithm, functionality) != 8);
	BUILD_BUG_ON(sizeof(struct i2c_algorithm) != 12);
	BUILD_BUG_ON(offsetof(struct i2c_adapter, algo) != 0x8);
	BUILD_BUG_ON(offsetof(struct i2c_adapter, lock_ops) != 0x10);
	BUILD_BUG_ON(offsetof(struct i2c_adapter, bus_lock) != 0x14);
	BUILD_BUG_ON(offsetof(struct i2c_adapter, timeout) != 0x74);
	BUILD_BUG_ON(offsetof(struct i2c_adapter, retries) != 0x78);
	BUILD_BUG_ON(offsetof(struct i2c_adapter, dev) != 0x80);
	BUILD_BUG_ON(offsetof(struct i2c_adapter, nr) != 0x190);
	BUILD_BUG_ON(offsetof(struct i2c_adapter, quirks) != 0x210);
	BUILD_BUG_ON(offsetof(struct i2c_lock_operations, lock_bus) != 0);
	BUILD_BUG_ON(offsetof(struct i2c_lock_operations, unlock_bus) != 8);
	BUILD_BUG_ON(offsetof(struct i2c_msg, flags) != 2);
	BUILD_BUG_ON(offsetof(struct i2c_msg, len) != 4);
	BUILD_BUG_ON(offsetof(struct i2c_msg, buf) != 8);
	BUILD_BUG_ON(sizeof(struct i2c_msg) != 12);
	BUILD_BUG_ON(offsetof(struct device, parent) != 0);
	BUILD_BUG_ON(offsetof(struct platform_device, dev) != 0x10);
	BUILD_BUG_ON(offsetof(struct dma_map_ops, alloc) != 0);
	BUILD_BUG_ON(offsetof(struct dma_map_ops, free) != 4);
}

static int __init dtt_i2c_sleep_init(void)
{
	struct resource *res;
	const char *why;
	int err = -ENODEV;

	check_layouts();
	transfers = passed = fallbacks = polls = 0;

	/* Without high-resolution timers a sleep of 200 us is one of 10 ms, with the bus locked. */
	if (hrtimer_resolution > 1000) {
		pr_err("not loaded: no high-resolution timers\n");
		return -ENODEV;
	}
	bus = i2c_get_adapter(BUS);
	if (!bus) {
		pr_err("not loaded: no I2C bus %d\n", BUS);
		return -ENODEV;
	}
	why = "the bus is not the stock driver's";
	if (bus->nr != BUS || bus->algo->master_xfer != ms_i2c_xfer || !bus->dev.parent)
		goto put;
	why = "the controller is at another address";
	res = platform_get_resource(to_platform_device(bus->dev.parent), IORESOURCE_MEM, 0);
	if (!res || res->start != DTT_REG_PHYS)
		goto put;

	err = -ENOMEM;
	why = "no memory";
	regs = ioremap(DTT_REG_PHYS, 0x100);
	if (!regs)
		goto put;
	buf = dma_alloc_coherent(NULL, PAGE_SIZE, &buf_phys, GFP_KERNEL);
	if (!buf)
		goto unmap;
	buf_miu = Chip_Phys_to_MIU(buf_phys);
	sleep_algo = kmemdup(bus->algo, sizeof(*sleep_algo), GFP_KERNEL);
	if (!sleep_algo)
		goto free;
	sleep_algo->master_xfer = dtt_i2c_xfer;

	i2c_lock_adapter(bus);
	if (bus->algo->master_xfer != ms_i2c_xfer) {
		err = -EBUSY;
		why = "the bus was taken over";
	} else if (!(rd8(R_CTRL) & CTRL_DMA) || !(rd8(R_DMA_EN) & 1) ||
		   (rd8(R_DMA_MODE) & MODE_IRQ)) {
		err = -ENODEV;
		why = "the controller is not in the stock driver's DMA mode";
	} else {
		err = 0;
		stock_algo = bus->algo;
		WRITE_ONCE(bus->algo, sleep_algo);
	}
	i2c_unlock_adapter(bus);
	if (!err) {
		pr_info("reads of 0x%02x on bus %d sleep\n", CHIP, BUS);
		return 0;
	}

	kfree(sleep_algo);
free:
	dma_free_coherent(NULL, PAGE_SIZE, buf, buf_phys);
unmap:
	iounmap(regs);
put:
	i2c_put_adapter(bus);
	pr_err("not loaded: %s\n", why);
	return err;
}

/*
 * Safe with transfers running. master_xfer is only ever called with the bus lock held, so once
 * we have the lock nobody is in dtt_i2c_xfer, and nobody can get in after the swap. But
 * i2c_transfer and i2c-dev also look at adap->algo without the lock: one of them may hold a
 * pointer to our copy and be preempted for any time. So the copy is not freed (64 bytes for
 * each load) and has only stock functions in it from here on.
 */
static void __exit dtt_i2c_sleep_exit(void)
{
	i2c_lock_adapter(bus);
	if (bus->algo == sleep_algo)
		WRITE_ONCE(bus->algo, stock_algo);
	WRITE_ONCE(sleep_algo->master_xfer, ms_i2c_xfer);
	i2c_unlock_adapter(bus);

	dma_free_coherent(NULL, PAGE_SIZE, buf, buf_phys);
	iounmap(regs);
	i2c_put_adapter(bus);
	pr_info("unloaded: %u transfers here, %u passed on, %u fallbacks, %u extra waits\n",
		transfers, passed, fallbacks, polls);
}

module_init(dtt_i2c_sleep_init);
module_exit(dtt_i2c_sleep_exit);
MODULE_LICENSE("GPL");
MODULE_INFO(dtt_src, DTT_SRC);	/* source-id */
MODULE_AUTHOR("DTT OS");
MODULE_DESCRIPTION("70mai A800S: motion sensor I2C reads sleep instead of spinning");
