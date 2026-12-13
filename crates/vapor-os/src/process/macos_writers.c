// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// Use the SDK's file flags, process states and vnode layout. No pointers to
// kernel records cross the boundary, and no path is opened during inspection.
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <stdint.h>
#include <string.h>
#include <sys/proc.h>
#include <sys/stat.h>

// A zero capacity requests only the process stamp. Reserve a spare slot for
// children so a full buffer cannot be mistaken for a complete list. A failed
// query returns -1. A malformed or over-limit response returns -2.
int vapor_writer_process(pid_t pid, uint64_t stamp[3], pid_t *children, size_t capacity) {
    if (pid <= 0 || !stamp || (capacity && !children) || capacity > INT_MAX / sizeof(pid_t)) return -1;
    struct proc_bsdinfo info = {0};
    if (proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, sizeof info) != sizeof info ||
        info.pbi_pid != (uint32_t)pid ||
        (info.pbi_status != SRUN && info.pbi_status != SSLEEP && info.pbi_status != SSTOP) ||
        (info.pbi_flags & PROC_FLAG_INEXIT) || !info.pbi_start_tvsec) return -1;
    stamp[0] = info.pbi_ppid;
    stamp[1] = info.pbi_start_tvsec;
    stamp[2] = info.pbi_start_tvusec;
    if (!capacity) return 0;
    errno = 0;
    int bytes = proc_listpids(PROC_PPID_ONLY, (uint32_t)pid, children, (int)(capacity * sizeof(pid_t)));
    if (bytes < 0 || (bytes == 0 && errno != 0)) return -1;
    if ((size_t)bytes >= capacity * sizeof(pid_t) || bytes % sizeof(pid_t)) return -2;
    return (int)((size_t)bytes / sizeof(pid_t));
}

// Return the byte count of a writable regular file's path, zero for unrelated
// descriptors, -1 for a failed query, or -2 for a writer without a unique path.
int vapor_writer_vnode(pid_t pid, int fd, uint64_t file[2], uint8_t *path, size_t capacity) {
    if (pid <= 0 || fd < 0 || !file || !path) return -1;
    struct vnode_fdinfowithpath info = {0};
    if (proc_pidfdinfo(pid, fd, PROC_PIDFDVNODEPATHINFO, &info, sizeof info) != sizeof info) return -1;
    const struct vinfo_stat *st = &info.pvip.vip_vi.vi_stat;
    if (!(info.pfi.fi_openflags & FWRITE)) return 0;
    if (!(st->vst_mode & S_IFMT)) return -2;
    if (!S_ISREG(st->vst_mode)) return 0;
    const char *name = info.pvip.vip_path;
    size_t len = strnlen(name, sizeof info.pvip.vip_path);
    if (st->vst_nlink != 1 || !st->vst_ino || name[0] != '/' ||
        len >= sizeof info.pvip.vip_path - 1 || len > capacity) return -2;
    file[0] = st->vst_dev;
    file[1] = st->vst_ino;
    memcpy(path, name, len);
    return (int)len;
}
