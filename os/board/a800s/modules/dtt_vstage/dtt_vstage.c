// SPDX-License-Identifier: GPL-2.0
/*
 * dtt_vstage: the way of the front and rear video from the encoder to the card without the
 * processor (stock 4.9.84 kernel of the A800S). README.md has the design and the evidence.
 *
 * COPY moves bytes with the chip's block copy engine (the kernel's own msys_dma_copy) into
 * pages of this module, out of the media memory the encoder writes to or out of other pages
 * of this module. Media memory is only ever read, and it is told by its pages: reserved, so
 * not Linux's own.
 *
 * PREALLOC and RAISE prepare a file for O_DIRECT behind its end. fat_direct_IO refuses a
 * write past mmu_private. The camera's fat.ko is not kernel.org's: its fallocate(KEEP_SIZE)
 * moves i_size and mmu_private to the new end. PREALLOC lets it allocate and puts both back;
 * RAISE then moves mmu_private over one write at a time, inside the file's own clusters.
 * Nothing here touches the FAT or a cluster number: allocation is fat.ko's alone.
 *
 * Copyright (C) 2026 the DTT OS authors
 */
#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/bug.h>
#include <linux/delay.h>
#include <linux/dma-mapping.h>
#include <linux/falloc.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/gfp.h>
#include <linux/ktime.h>
#include <linux/magic.h>
#include <linux/miscdevice.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/sched.h>
#include <linux/string.h>
#include <linux/uaccess.h>
#include <linux/writeback.h>
#include "dtt_vstage.h"

#define ORDER		8		/* 1 MiB */
#define MAX_BLOCKS	64
#define MIN_BLOCKS	8
#define PHYS_BASE	0x20000000u	/* of the RAM, seen by the processor */
#define MARGIN		256u		/* kept clear beside a copy that is not 64-aligned */
#define TAIL		16u
#define STUCK_US	200000
#define MAX_RAISE	(4u << 20)
#define MAX_PREALLOC	(128u << 20)

/* The stock kernel's own (vmlinux), from its disassembly. */
struct msys_dma_copy_cfg {
	u64 src;		/* addresses of the memory controller: physical - 0x20000000 */
	u64 dst;
	u32 len;
};
extern int msys_dma_copy(struct msys_dma_copy_cfg *cfg);
extern u64 Chip_Phys_to_MIU(u64 phys);
extern void Chip_Flush_MIU_Pipe(void);

static unsigned int blocks = 48;
module_param(blocks, uint, 0444);
MODULE_PARM_DESC(blocks, "1 MiB blocks to allocate, 8 to 64; fewer are taken if memory is short");

static void *block[MAX_BLOCKS];
static struct vs_info info;
static bool keep_blocks;		/* the engine may still write to them */
static DEFINE_MUTEX(copy_lock);
static DEFINE_MUTEX(fat_lock);
static atomic_t users = ATOMIC_INIT(0);
static struct inode *check_inode;	/* compared, never followed */
static unsigned long check_ino;

/* ---- copies ------------------------------------------------------------------------------ */

static bool inside(u32 blk, u32 off, u32 len, bool aligned)
{
	u32 margin = aligned ? 0 : MARGIN;

	return blk < info.blocks && len && len <= VS_BLOCK && off <= VS_BLOCK - len &&
	       off >= margin && off + len <= VS_BLOCK - margin;
}

/*
 * The engine's own wait. msys_dma_copy waits with down_interruptible and ignores its result.
 * A signal would end the wait, leave the semaphore one count ahead, and every later copy of
 * every user of the channel would come back one copy too early. So: no signals.
 */
static int engine(dma_addr_t src, dma_addr_t dst, u32 len)
{
	struct msys_dma_copy_cfg cfg = {
		.src = Chip_Phys_to_MIU(src), .dst = Chip_Phys_to_MIU(dst), .len = len,
	};
	sigset_t all, old;
	int ret;

	Chip_Flush_MIU_Pipe();
	sigfillset(&all);
	sigprocmask(SIG_SETMASK, &all, &old);
	ret = msys_dma_copy(&cfg);
	sigprocmask(SIG_SETMASK, &old, NULL);
	return ret < 0 ? ret : ret ? -EIO : 0;
}

/* Whether [phys, phys + len) is RAM that Linux does not manage: the media heaps. */
static bool media_memory(u64 phys, u32 len)
{
	unsigned long pfn, last;

	if (phys < PHYS_BASE || phys + len > 0xffffffffull)
		return false;
	last = (unsigned long)((phys + len - 1) >> PAGE_SHIFT);
	for (pfn = (unsigned long)(phys >> PAGE_SHIFT); pfn <= last; pfn++)
		if (!pfn_valid(pfn) || !PageReserved(pfn_to_page(pfn)))
			return false;
	return true;
}

/*
 * Out of the media memory. Its bytes are read by nobody here, so that they have all arrived
 * is for the caller to see: recorderd compares the last ones with the encoder's.
 */
static int copy_media(struct vs_copy *c)
{
	u64 phys = c->src_phys + PHYS_BASE;
	dma_addr_t da;
	int ret;

	if (!inside(c->dst_block, c->dst_off, c->len, !((c->dst_off | c->len) & 63)) ||
	    !media_memory(phys, c->len) || Chip_Phys_to_MIU(phys) != c->src_phys)
		return -EINVAL;
	if (info.copy_dead)
		return -EIO;
	da = dma_map_single(NULL, block[c->dst_block] + c->dst_off, c->len, DMA_FROM_DEVICE);
	ret = engine((dma_addr_t)phys, da, c->len);
	dma_unmap_single(NULL, da, c->len, DMA_FROM_DEVICE);
	info.copies++;
	c->waited_us = 0;
	if (ret)
		keep_blocks = true;
	return ret;
}

static int copy_inside(struct vs_copy *c)
{
	bool aligned = !((c->src_off | c->dst_off | c->len) & 63);
	dma_addr_t sa, da, ta;
	u32 n, i, waited = 0;
	u8 *s, *d;
	ktime_t t0;
	int ret;

	if (!inside(c->src_block, c->src_off, c->len, aligned) ||
	    !inside(c->dst_block, c->dst_off, c->len, aligned) || c->src_block == c->dst_block)
		return -EINVAL;
	if (info.copy_dead)
		return -EIO;
	s = block[c->src_block] + c->src_off;
	d = block[c->dst_block] + c->dst_off;

	/*
	 * The target's last bytes become the opposite of what will be copied there, in memory
	 * and not only in the cache: that tells a finished copy from a return that came early.
	 */
	n = min(c->len, TAIL);
	for (i = c->len - n; i < c->len; i++)
		d[i] = ~s[i];
	ta = dma_map_single(NULL, d + c->len - n, n, DMA_BIDIRECTIONAL);
	sa = dma_map_single(NULL, s, c->len, DMA_TO_DEVICE);
	da = dma_map_single(NULL, d, c->len, DMA_FROM_DEVICE);
	ret = engine(sa, da, c->len);
	if (!ret) {
		t0 = ktime_get();
		for (;;) {
			dma_sync_single_for_cpu(NULL, ta, n, DMA_FROM_DEVICE);
			if (!memcmp(d + c->len - n, s + c->len - n, n))
				break;
			waited = ktime_to_us(ktime_sub(ktime_get(), t0)) + 1;
			if (waited > STUCK_US) {
				/*
				 * An engine that works in units leaves the end of an odd copy out:
				 * an answer, not a fault. An aligned copy has no such excuse.
				 */
				keep_blocks = true;
				ret = -EILSEQ;
				if (aligned) {
					info.copy_dead = 1;
					pr_err("a copy of %u bytes did not finish; no more copies\n", c->len);
					ret = -EIO;
				}
				break;
			}
			usleep_range(20, 40);
		}
	}
	dma_unmap_single(NULL, da, c->len, DMA_FROM_DEVICE);
	dma_unmap_single(NULL, sa, c->len, DMA_TO_DEVICE);
	dma_unmap_single(NULL, ta, n, DMA_BIDIRECTIONAL);
	/* The channel does one copy after the other: this one done, all are. */
	if (!ret && aligned)
		keep_blocks = false;
	info.copies++;
	if (waited && ret != -EILSEQ) {
		info.early++;
		info.early_max_us = max(info.early_max_us, waited);
	}
	c->waited_us = waited;
	return ret;
}

/* ---- vfat -------------------------------------------------------------------------------- */

/*
 * struct msdos_inode_info ends with the VFS inode; mmu_private lies 0x58 bytes before it.
 * The code below, compared before anything is read or written there, is the camera's own
 * code that uses those places.
 */
#define MMU_PRIVATE(inode) ((loff_t *)((char *)(inode) - 0x58))

/* fat_direct_IO up to its first call: the test of mmu_private (ldrd r2, r3, [r1, #-88]). */
static const u8 direct_io_code[] = {
	0x2d, 0xe9, 0xff, 0x47, 0x8a, 0x46, 0x03, 0x68, 0xda, 0xf8, 0x08, 0x50, 0xd3, 0xf8, 0xc4, 0x40,
	0xda, 0xf8, 0x00, 0x30, 0xd0, 0xe9, 0x02, 0x67, 0x21, 0x68, 0xdb, 0x07, 0x09, 0xd5, 0x51, 0xe9,
	0x16, 0x23, 0x16, 0xeb, 0x05, 0x08, 0x47, 0xf1, 0x00, 0x09, 0x42, 0x45, 0x73, 0xeb, 0x09, 0x03,
	0x1e, 0xdb, 0x00, 0x23, 0x4f, 0xf0, 0x03, 0x0c, 0xca, 0x69, 0xcd, 0xe9, 0x02, 0x3c, 0x01, 0x93,
	0x0d, 0x4b, 0x00, 0x93, 0x53, 0x46, 0xd2, 0xf8, 0x84, 0x20,
};
/* fat_fallocate up to down_write ... */
static const u8 fallocate_code[] = {
	0x2d, 0xe9, 0xf0, 0x4f, 0x87, 0xb0, 0xd0, 0xf8, 0xc4, 0x00, 0x88, 0x46, 0x92, 0x46, 0x38, 0xf0,
	0x01, 0x05, 0x10, 0x9a, 0x04, 0x68, 0x11, 0x99, 0x05, 0x93, 0xe0, 0x69, 0x04, 0x92, 0x03, 0x91,
	0xd0, 0xf8, 0x58, 0xb3, 0x6a, 0xd1, 0x20, 0x88, 0x00, 0xf4, 0x70, 0x40, 0xb0, 0xf5, 0x00, 0x4f,
	0x64, 0xd1, 0x04, 0xf1, 0x74, 0x09, 0x48, 0x46,
};
/* ... and behind it, to the lines that are 70mai's: i_size and mmu_private = offset + len. */
#define FALLOCATE_2	0x3c
static const u8 fallocate_code2[] = {
	0x04, 0x9a, 0x03, 0x99, 0x05, 0x9b, 0x1a, 0xeb, 0x02, 0x06, 0x43, 0xeb, 0x01, 0x07, 0xb8, 0xf1,
	0x00, 0x0f, 0x3f, 0xd0, 0xa2, 0x6e, 0x00, 0x23, 0x52, 0x02, 0xb2, 0x42, 0x73, 0xeb, 0x07, 0x01,
	0x28, 0xda, 0xb0, 0x1a, 0xdb, 0xf8, 0x04, 0x10, 0x67, 0xeb, 0x03, 0x03, 0x00, 0x90, 0x01, 0x93,
	0xdd, 0xe9, 0x00, 0x23, 0x01, 0x39, 0x52, 0x18, 0xbb, 0xf8, 0x02, 0x10, 0x43, 0xf1, 0x00, 0x03,
	0xc1, 0xf1, 0x20, 0x0c, 0xb1, 0xf1, 0x20, 0x00, 0x03, 0xfa, 0x0c, 0xfc, 0x22, 0xfa, 0x01, 0xf1,
	0x58, 0xbf, 0x43, 0xfa, 0x00, 0xf0, 0x41, 0xea, 0x0c, 0x01, 0x58, 0xbf, 0x01, 0x43, 0x88, 0x46,
	0xb8, 0xf1, 0x00, 0x0f, 0x0d, 0xdc, 0x20, 0x46, 0xc4, 0xe9, 0x0c, 0x67, 0x44, 0xe9, 0x16, 0x67,
};

static bool same_code(const void *fn, u32 at, const u8 *want, size_t n)
{
	return !memcmp((const void *)(((unsigned long)fn & ~1ul) + at), want, n);
}

/* A plain file of a vfat whose driver is the one read for this; open for writing. */
static struct inode *fat_file(struct file *f)
{
	struct inode *inode = file_inode(f);
	struct super_block *sb = inode->i_sb;

	if (!(f->f_mode & FMODE_WRITE) || !S_ISREG(inode->i_mode))
		return ERR_PTR(-EBADF);
	if (sb->s_magic != MSDOS_SUPER_MAGIC || strcmp(sb->s_type->name, "vfat") ||
	    inode->i_mapping != &inode->i_data || f->f_mapping != inode->i_mapping ||
	    inode->i_data.host != inode || inode->i_blkbits != 9)
		return ERR_PTR(-EMEDIUMTYPE);
	if (!inode->i_mapping->a_ops->direct_IO || !f->f_op->fallocate ||
	    !same_code(inode->i_mapping->a_ops->direct_IO, 0, direct_io_code, sizeof(direct_io_code)) ||
	    !same_code(f->f_op->fallocate, 0, fallocate_code, sizeof(fallocate_code)) ||
	    !same_code(f->f_op->fallocate, FALLOCATE_2, fallocate_code2, sizeof(fallocate_code2)))
		return ERR_PTR(-ENOEXEC);
	return inode;
}

static loff_t allocated(struct inode *inode)
{
	return (loff_t)inode->i_blocks << 9;
}

static void fat_dead(const char *why)
{
	info.fat_dead = 1;
	pr_err("%s: no more PREALLOC or RAISE\n", why);
}

static void fat_out(struct vs_fat *a, struct inode *inode)
{
	a->size = i_size_read(inode);
	a->mapped = *MMU_PRIVATE(inode);
	a->allocated = allocated(inode);
}

/* size <= mmu_private <= clusters must hold on every file, always. */
static bool fat_sane(struct inode *inode)
{
	loff_t size = i_size_read(inode), mapped = *MMU_PRIVATE(inode);

	return size >= 0 && size <= mapped && mapped <= allocated(inode) && !(mapped & 511);
}

/*
 * Called twice on one new file: empty (mmu_private 0), and after 4096 bytes were written to
 * it (4096). Only then do PREALLOC and RAISE work. Reads only.
 */
static int fat_check(struct inode *inode, struct vs_fat *a)
{
	loff_t size, mapped, clusters;
	int ret = 0;

	if (!info.fat_step)
		info.fat_step = 1;
	inode_lock(inode);
	size = i_size_read(inode);
	mapped = *MMU_PRIVATE(inode);
	clusters = allocated(inode);
	if (!size) {
		if (mapped || clusters) {
			fat_dead("an empty file has mmu_private or clusters");
			ret = -EUCLEAN;
		} else {
			check_inode = inode;
			check_ino = inode->i_ino;
			info.fat_step = max(info.fat_step, 2u);
		}
	} else if (size == 4096 && info.fat_step >= 2 && inode == check_inode &&
		   inode->i_ino == check_ino) {
		if (mapped != 4096 || clusters < 4096) {
			fat_dead("mmu_private is not 4096 after 4096 bytes");
			ret = -EUCLEAN;
		} else {
			info.fat_step = 3;
		}
	} else {
		ret = -EINVAL;
	}
	fat_out(a, inode);
	inode_unlock(inode);
	return ret;
}

static int fat_prealloc(struct file *f, struct inode *inode, struct vs_fat *a)
{
	loff_t size, mapped, end;
	int err;

	if (!a->len || a->len > MAX_PREALLOC || (a->len & 4095))
		return -EINVAL;
	inode_lock(inode);
	size = i_size_read(inode);
	mapped = *MMU_PRIVATE(inode);
	end = size + a->len;
	err = !fat_sane(inode) ? -EUCLEAN : (mapped != size || (size & 4095)) ? -EINVAL : 0;
	inode_unlock(inode);
	if (err)
		return err;

	err = vfs_fallocate(f, FALLOC_FL_KEEP_SIZE, size, a->len);

	inode_lock(inode);
	if (i_size_read(inode) == size && *MMU_PRIVATE(inode) == mapped) {
		/* There already, or it failed: then the caller's error says so. */
		if (!err && allocated(inode) < end)
			err = -EUCLEAN;
	} else if (!err && i_size_read(inode) == end && *MMU_PRIVATE(inode) == end &&
		   allocated(inode) >= end) {
		/*
		 * 70mai's fallocate. Nobody has written: a write would have moved i_size again.
		 * It also put the new size into the directory entry's buffer; writing the inode
		 * corrects that at once, not at the next sync.
		 */
		i_size_write(inode, size);
		*MMU_PRIVATE(inode) = mapped;
		mark_inode_dirty(inode);
		info.vendor_sizes++;
	} else {
		fat_dead("fallocate left sizes nobody expected");
		err = -EUCLEAN;
	}
	fat_out(a, inode);
	inode_unlock(inode);
	if (!err)
		err = sync_inode_metadata(inode, 0);
	return err;
}

static int fat_raise(struct inode *inode, struct vs_fat *a)
{
	loff_t size;
	int ret = 0;

	inode_lock(inode);
	size = i_size_read(inode);
	if (!fat_sane(inode)) {
		fat_dead("size, mmu_private and clusters do not agree");
		ret = -EUCLEAN;
	} else if (a->upto > allocated(inode) || (a->upto & 511) || (size & 511) ||
		   a->upto <= size || a->upto > size + MAX_RAISE) {
		ret = -EINVAL;
	} else if (*MMU_PRIVATE(inode) < (loff_t)a->upto) {
		*MMU_PRIVATE(inode) = a->upto;
	}
	fat_out(a, inode);
	inode_unlock(inode);
	return ret;
}

static long do_fat(unsigned int cmd, struct vs_fat *a)
{
	struct inode *inode;
	struct file *f = fget(a->fd);
	long ret;

	if (!f)
		return -EBADF;
	mutex_lock(&fat_lock);
	inode = fat_file(f);
	if (IS_ERR(inode))
		ret = PTR_ERR(inode);
	else if (info.fat_dead)
		ret = -EUCLEAN;
	else if (cmd == VS_FATCHECK)
		ret = fat_check(inode, a);
	else if (info.fat_step != 3)
		ret = -EPERM;
	else if (cmd == VS_PREALLOC)
		ret = fat_prealloc(f, inode, a);
	else
		ret = fat_raise(inode, a);
	mutex_unlock(&fat_lock);
	fput(f);
	return ret;
}

/* ---- the device -------------------------------------------------------------------------- */

static long vs_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	void __user *p = (void __user *)arg;
	struct vs_copy c;
	struct vs_fat a;
	long ret;

	switch (cmd) {
	case VS_INFO:
		return copy_to_user(p, &info, sizeof(info)) ? -EFAULT : 0;
	case VS_COPY:
		if (copy_from_user(&c, p, sizeof(c)))
			return -EFAULT;
		mutex_lock(&copy_lock);
		ret = c.src_block == VS_MEDIA ? copy_media(&c) : copy_inside(&c);
		mutex_unlock(&copy_lock);
		return !ret && copy_to_user(p, &c, sizeof(c)) ? -EFAULT : ret;
	case VS_FATCHECK:
	case VS_PREALLOC:
	case VS_RAISE:
		if (copy_from_user(&a, p, sizeof(a)))
			return -EFAULT;
		ret = do_fat(cmd, &a);
		return copy_to_user(p, &a, sizeof(a)) ? -EFAULT : ret;
	}
	return -ENOTTY;
}

/* Single pages with their own counts, so that get_user_pages (O_DIRECT) takes them. */
static int vs_mmap(struct file *file, struct vm_area_struct *vma)
{
	unsigned long size = vma->vm_end - vma->vm_start, at;
	int ret;

	if (vma->vm_pgoff || size > (unsigned long)info.blocks * VS_BLOCK || !(vma->vm_flags & VM_SHARED))
		return -EINVAL;
	vma->vm_flags |= VM_DONTCOPY | VM_DONTEXPAND | VM_DONTDUMP;
	for (at = 0; at < size; at += PAGE_SIZE) {
		ret = vm_insert_page(vma, vma->vm_start + at,
				     virt_to_page(block[at / VS_BLOCK] + at % VS_BLOCK));
		if (ret)
			return ret;
	}
	return 0;
}

/* One user: two would hand out the same blocks. */
static int vs_open(struct inode *inode, struct file *file)
{
	return atomic_cmpxchg(&users, 0, 1) ? -EBUSY : nonseekable_open(inode, file);
}

static int vs_release(struct inode *inode, struct file *file)
{
	atomic_set(&users, 0);
	return 0;
}

static const struct file_operations vs_fops = {
	.owner = THIS_MODULE,
	.open = vs_open,
	.release = vs_release,
	.unlocked_ioctl = vs_ioctl,
	.mmap = vs_mmap,
};

static struct miscdevice vs_misc = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "dtt_vstage",
	.fops = &vs_fops,
	.mode = 0600,
};

/* The stock kernel's offsets, from the disassembly of fat.ko and of the functions named. */
static inline void check_layouts(void)
{
	BUILD_BUG_ON(sizeof(struct page) != 32);			/* split_page */
	BUILD_BUG_ON(offsetof(struct page, _refcount) != 16);
	BUILD_BUG_ON(offsetof(struct inode, i_sb) != 28);		/* fat_fallocate */
	BUILD_BUG_ON(offsetof(struct inode, i_ino) != 36);		/* fat_bmap */
	BUILD_BUG_ON(offsetof(struct inode, i_nlink) != 40);		/* fat_evict_inode */
	BUILD_BUG_ON(offsetof(struct inode, i_size) != 48);
	BUILD_BUG_ON(offsetof(struct inode, i_mtime) != 64);
	BUILD_BUG_ON(offsetof(struct inode, i_blkbits) != 100);		/* fat_get_block */
	BUILD_BUG_ON(offsetof(struct inode, i_blocks) != 104);
	BUILD_BUG_ON(sizeof(((struct inode *)0)->i_blocks) != 4);
	BUILD_BUG_ON(offsetof(struct inode, i_size_seqcount) != 108);
	BUILD_BUG_ON(offsetof(struct inode, i_rwsem) != 116);
	BUILD_BUG_ON(offsetof(struct inode, i_data) != 236);		/* fat_evict_inode */
	BUILD_BUG_ON(offsetof(struct super_block, s_blocksize_bits) != 12);
	BUILD_BUG_ON(offsetof(struct super_block, s_blocksize) != 16);
	BUILD_BUG_ON(offsetof(struct super_block, s_maxbytes) != 24);	/* vfs_fallocate */
	BUILD_BUG_ON(offsetof(struct super_block, s_flags) != 52);	/* fat_truncate_blocks */
	BUILD_BUG_ON(offsetof(struct super_block, s_bdev) != 132);
	BUILD_BUG_ON(offsetof(struct super_block, s_fs_info) != 856);
	BUILD_BUG_ON(offsetof(struct address_space, nrpages) != 72);	/* generic_file_direct_write */
	BUILD_BUG_ON(offsetof(struct address_space, a_ops) != 84);
	BUILD_BUG_ON(offsetof(struct address_space_operations, direct_IO) != 44);
	BUILD_BUG_ON(offsetof(struct file, f_inode) != 16);		/* vfs_fallocate */
	BUILD_BUG_ON(offsetof(struct file, f_op) != 20);
	BUILD_BUG_ON(offsetof(struct file, f_mode) != 48);
	BUILD_BUG_ON(offsetof(struct file, f_mapping) != 196);
	BUILD_BUG_ON(offsetof(struct file_operations, fallocate) != 100);
	BUILD_BUG_ON(offsetof(struct vm_area_struct, vm_mm) != 32);	/* vm_insert_page */
	BUILD_BUG_ON(offsetof(struct vm_area_struct, vm_page_prot) != 36);
	BUILD_BUG_ON(offsetof(struct vm_area_struct, vm_flags) != 40);
	BUILD_BUG_ON(offsetof(struct msys_dma_copy_cfg, len) != 16);
}

static void free_blocks(void)
{
	u32 i, k;

	for (i = 0; i < MAX_BLOCKS && block[i]; i++)
		for (k = 0; k < VS_BLOCK; k += PAGE_SIZE)
			free_page((unsigned long)block[i] + k);
}

static int __init vs_init(void)
{
	int ret;
	u32 i;

	check_layouts();
	if (blocks < MIN_BLOCKS || blocks > MAX_BLOCKS)
		return -EINVAL;
	for (i = 0; i < blocks; i++) {
		block[i] = (void *)__get_free_pages(GFP_KERNEL | __GFP_ZERO | __GFP_NOWARN | __GFP_NORETRY, ORDER);
		if (!block[i])
			break;
		split_page(virt_to_page(block[i]), ORDER);
	}
	if (i < MIN_BLOCKS) {
		pr_err("only %u contiguous MiB free, %u wanted\n", i, blocks);
		free_blocks();
		return -ENOMEM;
	}
	info.blocks = i;
	ret = misc_register(&vs_misc);
	if (ret) {
		free_blocks();
		return ret;
	}
	pr_info("loaded, %u of %u MiB\n", info.blocks, blocks);
	return 0;
}

static void __exit vs_exit(void)
{
	misc_deregister(&vs_misc);
	if (!keep_blocks)
		free_blocks();
	pr_info("unloaded after %u copies, %u early%s\n", info.copies, info.early,
		keep_blocks ? ", blocks not freed" : "");
}

module_init(vs_init);
module_exit(vs_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("DTT OS: video to the card with the copy engine and direct vfat writes");
MODULE_INFO(dtt_src, DTT_SRC);
