#define _GNU_SOURCE
#include <cpuid.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/stat.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

static void persist(void *p) {
    unsigned a,b,c,d;
    if (__get_cpuid_count(7,0,&a,&b,&c,&d) && (b & (1u<<24))) {
        __asm__ volatile("clwb (%0)" :: "r"(p) : "memory");
        puts("WRITEBACK=CLWB");
    } else {
        __asm__ volatile("clflush (%0)" :: "r"(p) : "memory");
        puts("WRITEBACK=CLFLUSH");
    }
    __asm__ volatile("sfence" ::: "memory");
    puts("FENCE_ACK");
}
int main(int argc, char **argv) {
    setvbuf(stdout,NULL,_IONBF,0);
    if (argc < 3) return 2;
    const int prepare = !strcmp(argv[1],"prepare"), check = !strcmp(argv[1],"check"), recover = !strcmp(argv[1],"recover") || check;
    if (!prepare && !recover && strcmp(argv[1],"dirty") && strcmp(argv[1],"fenced")) return 2;
    uint64_t value = prepare ? UINT64_C(0x1111111111111111) : UINT64_C(0x2222222222222222);
    if (argc > 3) { char *end; value=strtoull(argv[3],&end,0); if (*end) return 2; }
    int fd=open(argv[2],recover ? O_RDONLY : O_RDWR|(prepare ? O_CREAT|O_EXCL : 0),0600);
    if (fd<0) { perror("open word"); return 1; }
    if (prepare && (fallocate(fd,0,0,4096) || fsync(fd))) { perror("allocate"); return 1; }
    struct stat st; struct statx sx;
    if (fstat(fd,&st) || (check ? st.st_size < 4096 : st.st_size != 4096) || statx(fd,"",AT_EMPTY_PATH,STATX_ALL,&sx)) return 1;
    if (!(sx.stx_attributes_mask & STATX_ATTR_DAX) || !(sx.stx_attributes & STATX_ATTR_DAX)) {
        fputs("FAIL: word inode lacks DAX\n",stderr); return 1;
    }
    volatile uint64_t *p=mmap(NULL,4096,PROT_READ|(recover?0:PROT_WRITE),MAP_SHARED_VALIDATE|MAP_SYNC,fd,0);
    if (p==MAP_FAILED) { perror("word MAP_SYNC"); return 1; }
    if (check) { printf("DAX_FILE_CHECK_PASS path=%s\n",argv[2]); return 0; }
    printf("WORD_BEFORE=0x%016" PRIx64 "\n",*p);
    if (recover) {
        printf("RECOVER_VALUE=0x%016" PRIx64 "\n",*p);
        if (argc > 3 && *p != value) { puts("RECOVER_MISMATCH"); return 1; }
        puts("RECOVER_OK"); return 0;
    }
    *p=value; /* Exactly one aligned eight-byte workload store. */
    if (prepare || !strcmp(argv[1],"fenced")) persist((void *)p);
    if (*p != value) return 1;
    printf("WORD_AFTER=0x%016" PRIx64 "\n",*p);
    if (prepare) {
        if (fsync(fd)) { perror("baseline fsync"); return 1; }
        int dir=open("/mnt",O_RDONLY|O_DIRECTORY);
        if (dir<0 || fsync(dir)) { perror("baseline directory fsync"); return 1; }
        close(dir); munmap((void*)p,4096); close(fd);
        puts("BASELINE_ACK_STABLE"); return 0;
    }
    printf("READY mode=%s value=0x%016" PRIx64 "\n",argv[1],value);
    /* No munmap, close, msync, fsync, sync, or orderly guest shutdown after READY. */
    for (;;) pause();
}
