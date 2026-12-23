/* SPDX-License-Identifier: GPL-2.0 */
/* ioctls of /dev/dtt_vstage; recorderd/src/stage/dev.rs has the same numbers and layouts. */
#ifndef DTT_VSTAGE_H
#define DTT_VSTAGE_H
#include <linux/ioctl.h>
#include <linux/types.h>

#define VS_BLOCK	(1u << 20)
#define VS_MEDIA	0xffffffffu

struct vs_info {
	__u32 blocks;		/* 1 MiB blocks, mapped one behind the other by mmap */
	__u32 copies;
	__u32 early;		/* msys_dma_copy came back before the last byte was there */
	__u32 early_max_us;	/* the longest wait after such a return */
	__u32 copy_dead;	/* an aligned copy never finished: no further ones */
	__u32 fat_step;		/* 0 code not checked, 1 code ok, 2 empty file ok, 3 all ok */
	__u32 fat_dead;		/* FAT was not as expected: PREALLOC and RAISE refuse */
	__u32 vendor_sizes;	/* fallocate(KEEP_SIZE) moved the size and it was put back */
};

/* -EILSEQ: 200 ms later the last bytes were still not there (only if not 64-aligned) */
struct vs_copy {
	__u64 src_phys;		/* src_block VS_MEDIA: address in the media memory, as MI gives it */
	__u32 src_block, src_off, dst_block, dst_off, len;
	__u32 waited_us;	/* out: after msys_dma_copy's return */
};

struct vs_fat {
	__s32 fd;
	__u32 len;		/* PREALLOC: bytes wanted behind the file's size */
	__u64 upto;		/* RAISE: end of the write that comes next */
	__u64 size, mapped, allocated;	/* out: i_size, mmu_private, clusters */
};

#define VS_INFO		_IOR('V', 1, struct vs_info)
#define VS_COPY		_IOWR('V', 2, struct vs_copy)
#define VS_FATCHECK	_IOWR('V', 3, struct vs_fat)
#define VS_PREALLOC	_IOWR('V', 4, struct vs_fat)
#define VS_RAISE	_IOWR('V', 5, struct vs_fat)
#endif
