// SPDX-License-Identifier: GPL-2.0
/*
 * dtt_flash_cpu: writes and erases of the internal flash run on CPU 1.
 *
 * Every interrupt of the picture path (sensor, ISP, scaler, encoder) is handled on CPU 0. While
 * the stock flash driver writes or erases there, a frame can be left out: about 2 in 5 files of
 * 256 KB written and removed on CPU 0 cost one, none did on CPU 1 (README.md). This module puts
 * the three functions of the flash chip that program or erase it behind a work queue on CPU 1.
 * The stock functions do the work, with the same arguments; the caller sleeps until they
 * return. Reads are not touched, and neither is the write in a kernel panic.
 *
 * It hooks the chip and not its partitions: mtd_erase_callback() looks at the partition's
 * _erase to know that it must turn the address back into the partition's own.
 *
 * It loads only on the kernel it was made for: the functions it finds must be the ones it
 * knows by name. There is no unloading (a caller may be about to enter one of our functions);
 * `enabled` = 0 passes everything straight on.
 *
 * Copyright (C) 2026 the DTT OS authors
 */
#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/bug.h>
#include <linux/cpumask.h>
#include <linux/err.h>
#include <linux/kallsyms.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/mtd/mtd.h>
#include <linux/preempt.h>
#include <linux/workqueue.h>

#define FLASH_CPU	1
#define MAX_PARTS	32

/* drivers/mtd/mtdpart.c, which has no header for it. */
struct mtd_part {
	struct mtd_info mtd;
	struct mtd_info *master;
	uint64_t offset;
	struct list_head list;
};

static int (*stock_erase)(struct mtd_info *mtd, struct erase_info *instr);
static int (*stock_write)(struct mtd_info *mtd, loff_t to, size_t len, size_t *retlen,
			  const u_char *buf);
static int (*stock_write_oob)(struct mtd_info *mtd, loff_t to, struct mtd_oob_ops *ops);

static struct workqueue_struct *queue;

static bool enabled = true;
module_param(enabled, bool, 0644);
MODULE_PARM_DESC(enabled, "0: writes and erases run where they are called, as without the module");

/* Counted on CPU 1, one at a time. */
static unsigned int writes, erases;
module_param(writes, uint, 0444);
MODULE_PARM_DESC(writes, "count: writes done on CPU 1");
module_param(erases, uint, 0444);
MODULE_PARM_DESC(erases, "count: erases done on CPU 1");

struct flash_op {
	struct work_struct work;
	struct mtd_info *mtd;
	struct erase_info *instr;	/* an erase, or */
	struct mtd_oob_ops *oob;	/* a write with spare bytes, or */
	const u_char *buf;		/* a write */
	loff_t to;
	size_t len;
	size_t *retlen;
	int ret;
};

static void flash_op_run(struct work_struct *work)
{
	struct flash_op *op = container_of(work, struct flash_op, work);

	if (op->instr) {
		erases++;
		op->ret = stock_erase(op->mtd, op->instr);
	} else {
		writes++;
		if (op->oob)
			op->ret = stock_write_oob(op->mtd, op->to, op->oob);
		else
			op->ret = stock_write(op->mtd, op->to, op->len, op->retlen, op->buf);
	}
}

/* A caller that cannot sleep is none the stock driver allows; it is left to it all the same. */
static bool moves(void)
{
	return READ_ONCE(enabled) && cpu_online(FLASH_CPU) && !in_atomic() && !irqs_disabled();
}

static int flash_op_do(struct flash_op *op)
{
	INIT_WORK_ONSTACK(&op->work, flash_op_run);
	queue_work_on(FLASH_CPU, queue, &op->work);
	flush_work(&op->work);
	destroy_work_on_stack(&op->work);
	return op->ret;
}

static int dtt_erase(struct mtd_info *mtd, struct erase_info *instr)
{
	struct flash_op op = { .mtd = mtd, .instr = instr };

	return moves() ? flash_op_do(&op) : stock_erase(mtd, instr);
}

static int dtt_write(struct mtd_info *mtd, loff_t to, size_t len, size_t *retlen,
		     const u_char *buf)
{
	struct flash_op op = { .mtd = mtd, .to = to, .len = len, .retlen = retlen, .buf = buf };

	return moves() ? flash_op_do(&op) : stock_write(mtd, to, len, retlen, buf);
}

static int dtt_write_oob(struct mtd_info *mtd, loff_t to, struct mtd_oob_ops *ops)
{
	struct flash_op op = { .mtd = mtd, .to = to, .oob = ops };

	return moves() ? flash_op_do(&op) : stock_write_oob(mtd, to, ops);
}

/* The layouts of the stock kernel, from its disassembly (README.md). */
static void __init check_layouts(void)
{
	BUILD_BUG_ON(offsetof(struct mtd_info, type) != 0);
	BUILD_BUG_ON(offsetof(struct mtd_info, flags) != 0x4);
	BUILD_BUG_ON(offsetof(struct mtd_info, size) != 0x8);
	BUILD_BUG_ON(offsetof(struct mtd_info, index) != 0x3c);
	BUILD_BUG_ON(offsetof(struct mtd_info, _erase) != 0x58);
	BUILD_BUG_ON(offsetof(struct mtd_info, _write) != 0x6c);
	BUILD_BUG_ON(offsetof(struct mtd_info, _panic_write) != 0x70);
	BUILD_BUG_ON(offsetof(struct mtd_info, _write_oob) != 0x78);
	BUILD_BUG_ON(offsetof(struct mtd_part, master) != 0x210);
	BUILD_BUG_ON(offsetof(struct mtd_part, offset) != 0x218);
	BUILD_BUG_ON(offsetof(struct erase_info, addr) != 0x8);
}

/* Whether p is the kernel function of that name (bit 0 of a pointer says Thumb). */
static bool __init is_function(const void *p, const char *name)
{
	unsigned long at = kallsyms_lookup_name(name);

	return at && ((unsigned long)p & ~1UL) == (at & ~1UL);
}

/* The chip under partition n, 0 if there is no such partition, an error if it is not as known. */
static struct mtd_info __init *chip_under(int n)
{
	struct mtd_info *mtd = get_mtd_device(NULL, n), *chip = ERR_PTR(-ENODEV);

	if (IS_ERR(mtd))
		return NULL;
	if (is_function(mtd->_write, "part_write") && is_function(mtd->_erase, "part_erase"))
		chip = container_of(mtd, struct mtd_part, mtd)->master;
	put_mtd_device(mtd);
	return chip;
}

static int __init dtt_flash_cpu_init(void)
{
	struct mtd_info *chip = chip_under(0);
	int n;

	check_layouts();
	writes = erases = 0;
	if (IS_ERR_OR_NULL(chip)) {
		pr_err("not loaded: mtd0 is not a partition as the stock kernel makes them\n");
		return -ENODEV;
	}
	/* UBI makes its volumes MTD devices only with gluebi, which this kernel does not have. */
	for (n = 1; n < MAX_PARTS; n++) {
		struct mtd_info *c = chip_under(n);

		if (!c)
			break;
		if (c != chip) {
			pr_err("not loaded: mtd%d is not on the chip of mtd0\n", n);
			return -ENODEV;
		}
	}
	if (chip->type != MTD_NANDFLASH || !is_function(chip->_erase, "nand_erase") ||
	    !is_function(chip->_write, "nand_write") ||
	    !is_function(chip->_write_oob, "nand_write_oob")) {
		pr_err("not loaded: the chip's functions are %ps, %ps and %ps\n",
		       chip->_erase, chip->_write, chip->_write_oob);
		return -ENODEV;
	}
	/* MEM_RECLAIM: writeback of /data may be what frees the memory a new worker would need. */
	queue = alloc_workqueue("dtt_flash", WQ_MEM_RECLAIM, 1);
	if (!queue)
		return -ENOMEM;

	stock_erase = chip->_erase;
	stock_write = chip->_write;
	stock_write_oob = chip->_write_oob;
	smp_wmb();	/* the stock functions before ours can be called */
	WRITE_ONCE(chip->_erase, dtt_erase);
	WRITE_ONCE(chip->_write, dtt_write);
	WRITE_ONCE(chip->_write_oob, dtt_write_oob);
	pr_info("writes and erases of %d flash partitions run on CPU %d\n", n, FLASH_CPU);
	return 0;
}

module_init(dtt_flash_cpu_init);
MODULE_LICENSE("GPL");
MODULE_INFO(dtt_src, DTT_SRC);	/* source-id */
MODULE_AUTHOR("DTT OS");
MODULE_DESCRIPTION("70mai A800S: writes and erases of the internal flash run on CPU 1");
