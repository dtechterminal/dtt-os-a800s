// SPDX-License-Identifier: GPL-2.0
/*
 * Test only: bus 2 of the camera for a kernel in QEMU, with traffic on it (run.sh).
 *
 * It exports what the stock kernel exports (ms_i2c_xfer, Chip_Phys_to_MIU), has a controller
 * that is a page of RAM, and runs threads that transfer without a pause while init.rs loads and
 * unloads dtt_i2c_sleep. The controller works when the module goes to sleep: a kprobe on
 * usleep_range sees the start bit, does the transfer and sets the done bit.
 *
 * Copyright (C) 2026 the DTT OS authors
 */
#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/delay.h>
#include <linux/i2c.h>
#include <linux/io.h>
#include <linux/kprobes.h>
#include <linux/kthread.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/random.h>
#include <linux/sched.h>

#define MIU_BASE 0x20000000

static unsigned int errors, stock_calls, served, checked, fail;
module_param(errors, uint, 0444);
module_param(stock_calls, uint, 0444);
module_param(served, uint, 0444);	/* transfers done by the controller page */
module_param(checked, uint, 0444);	/* transfers the threads compared */
module_param(fail, uint, 0644);		/* 1: no acknowledge, 2: never done, 3: late, 4: one in 50 fails */

static u32 __iomem *regs;		/* one 32-bit word for two of the driver's byte offsets */
static u8 pointer;
static int late;
static atomic_t in_stock = ATOMIC_INIT(0);

#define REG(r) (regs + ((r) >> 1))

#define fault(fmt, ...) do {						\
	if (errors++ < 20)						\
		pr_err("ERROR: " fmt "\n", ##__VA_ARGS__);		\
} while (0)

static u8 value(u16 addr, unsigned int i)
{
	return (i * 7 + addr) & 0xff;
}

static void serve(void)
{
	bool read = readl(REG(0x46)) & 0x40;
	u32 len = readl(REG(0x54)) | readl(REG(0x56)) << 16;
	unsigned int bad = fail == 4 ? (prandom_u32() % 50 ? 0 : 1 + prandom_u32() % 2) : fail;
	u32 i;

	writel(0, REG(0x5e));
	writel(0, REG(0x48));
	writel(0, REG(0x04));
	if (atomic_read(&in_stock))
		fault("a transfer here while the stock function runs");
	if (readl(REG(0x5c)) != 0x4c)
		fault("address %x", readl(REG(0x5c)));
	if (bad == 2)
		return;
	if (bad == 1) {
		writel(0x100, REG(0x04));
	} else if (read) {
		phys_addr_t at = (readl(REG(0x42)) | readl(REG(0x44)) << 16) + MIU_BASE;
		u8 *to = phys_to_virt(at);

		for (i = 0; i < len; i++)
			to[i] = value(0x4c, pointer + i);
		served++;
	} else {
		if ((readl(REG(0x52)) & 0xff) != 1 || len)
			fault("write of %u, read of %u", readl(REG(0x52)) & 0xff, len);
		pointer = readl(REG(0x4a));
	}
	if (bad == 3)
		late = 1;	/* done at the module's next sleep */
	else
		writel(1, REG(0x48));
}

static int on_usleep(struct kprobe *p, struct pt_regs *r)
{
	if (readl(REG(0x5e)) & 1)
		serve();
	else if (late && !--late)
		writel(1, REG(0x48));
	return 0;
}

static struct kprobe probe = { .symbol_name = "usleep_range", .pre_handler = on_usleep };

int ms_i2c_xfer(struct i2c_adapter *adap, struct i2c_msg *msgs, int num)
{
	static u8 at;
	int i, j;

	if (atomic_inc_return(&in_stock) != 1)
		fault("two transfers at a time");
	stock_calls++;
	udelay(30);
	for (i = 0; i < num; i++) {
		if (msgs[i].flags & I2C_M_RD)
			for (j = 0; j < msgs[i].len; j++)
				msgs[i].buf[j] = value(msgs[i].addr, at + j);
		else
			at = msgs[i].buf[0];
	}
	atomic_dec(&in_stock);
	return num;
}
EXPORT_SYMBOL(ms_i2c_xfer);

u64 Chip_Phys_to_MIU(u64 phys)
{
	return phys - MIU_BASE;
}
EXPORT_SYMBOL(Chip_Phys_to_MIU);

static u32 functionality(struct i2c_adapter *adap)
{
	return 0x0eff0009;
}

static const struct i2c_algorithm algo = { .master_xfer = ms_i2c_xfer, .functionality = functionality };
static struct i2c_adapter adapter = { .owner = THIS_MODULE, .name = "fake", .algo = &algo, .nr = 2 };

static int traffic(void *arg)
{
	static const u16 addr[] = { 0x4c, 0x4c, 0x4c, 0x30, 0x27 };
	unsigned int me = (unsigned long)arg;
	u8 reg, in[40];

	while (!kthread_should_stop()) {
		u16 a = addr[me % ARRAY_SIZE(addr)];
		u16 len = me == 1 ? 33 : 1 + prandom_u32() % 32;
		struct i2c_msg m[2] = {
			{ .addr = a, .len = 1, .buf = &reg },
			{ .addr = a, .len = len, .flags = I2C_M_RD, .buf = in },
		};
		int i, r;

		reg = prandom_u32();
		memset(in, 0xee, sizeof(in));
		r = i2c_transfer(&adapter, m, 2);
		if (r != 2)
			fault("0x%02x: result %d", a, r);
		for (i = 0; i < len; i++)
			if (in[i] != value(a, reg + i)) {
				fault("0x%02x register %u length %u: byte %d is wrong", a, reg, len, i);
				break;
			}
		if (in[len] != 0xee)
			fault("written past the end");
		checked++;
		cond_resched();
	}
	return 0;
}

/* The I2C core and i2c-dev use adap->algo without the bus lock and can be preempted there. */
static int no_lock(void *arg)
{
	while (!kthread_should_stop()) {
		const struct i2c_algorithm *a = READ_ONCE(adapter.algo);

		msleep(20);
		if (!a->master_xfer || a->functionality(&adapter) != 0x0eff0009)
			fault("functionality");
	}
	return 0;
}

static struct resource res = { .start = DTT_REG_PHYS, .end = DTT_REG_PHYS + 0x1ff, .flags = IORESOURCE_MEM };
static struct platform_device dev = { .name = "fake-i2c", .id = 2, .resource = &res, .num_resources = 1 };

static int __init fake_init(void)
{
	int err;
	unsigned long i;

	regs = ioremap(DTT_REG_PHYS, 0x200);
	if (!regs)
		return -ENOMEM;
	memset_io(regs, 0, 0x200);
	writel(0x6a, REG(0x00));
	writel(1, REG(0x20));
	err = register_kprobe(&probe);
	if (err)
		return err;
	err = platform_device_register(&dev);
	if (err)
		return err;
	adapter.dev.parent = &dev.dev;
	err = i2c_add_numbered_adapter(&adapter);
	if (err)
		return err;
	for (i = 0; i < 6; i++)
		kthread_run(traffic, (void *)i, "traffic/%lu", i);
	kthread_run(no_lock, NULL, "no_lock");
	return 0;	/* never unloaded */
}
module_init(fake_init);
MODULE_LICENSE("GPL");
