#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/stat.h>
#include <linux/stat.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc != 2) return 2;
    int fd = open(argv[1], O_RDWR|O_CREAT, 0600);
    if (fd < 0 || ftruncate(fd,4096)) { perror("open/size"); return 1; }
    struct statx s;
    if (statx(fd,"",AT_EMPTY_PATH,STATX_ALL,&s)) { perror("statx"); return 1; }
    if (!(s.stx_attributes_mask & STATX_ATTR_DAX) || !(s.stx_attributes & STATX_ATTR_DAX)) {
        fprintf(stderr,"FAIL: inode lacks STATX_ATTR_DAX\n"); return 1;
    }
    char *p = mmap(NULL,4096,PROT_READ|PROT_WRITE,MAP_SHARED_VALIDATE|MAP_SYNC,fd,0);
    if (p == MAP_FAILED) { perror("MAP_SYNC"); return 1; }
    strcpy(p,"CXL-FSDAX-PROBE-v1");
    __asm__ volatile("clflush (%0)" :: "r"(p) : "memory");
    __asm__ volatile("sfence" ::: "memory");
    if (msync(p,4096,MS_SYNC)) { perror("msync"); return 1; }
    if (strcmp(p,"CXL-FSDAX-PROBE-v1")) return 1;
    puts("PASS: STATX_ATTR_DAX + MAP_SHARED_VALIDATE|MAP_SYNC + mapped write/read + CLFLUSH/SFENCE");
    munmap(p,4096); close(fd); return 0;
}
