#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <immintrin.h>
#define MAP_SHARED_VALIDATE 0x03
#define MAP_SYNC 0x80000
static double now(){struct timespec t;clock_gettime(CLOCK_MONOTONIC,&t);return t.tv_sec*1e6+t.tv_nsec/1e3;}
int main(int argc,char**argv){
  size_t blk=512*1024, n=atoi(argv[2]); size_t len=blk*n;
  int fd=open(argv[1],O_RDWR|O_CREAT|O_TRUNC,0600); if(ftruncate(fd,len))return 1;
  double z0=now(); static char zeros[1<<20];
  for(size_t o=0;o<len;o+=sizeof zeros) if(pwrite(fd,zeros,sizeof zeros,o)!=sizeof zeros){perror("pwrite");return 1;}
  fsync(fd); double z1=now();
  char*p=mmap(0,len,PROT_READ|PROT_WRITE,MAP_SHARED_VALIDATE|MAP_SYNC,fd,0);
  double t0=now();
  for(size_t i=0;i<n;i++){ char*h=p+i*blk; memcpy(h,"0123456789abcdefghij",20); _mm_clwb(h); _mm_sfence(); }
  double t1=now();
  printf("%zu MiB: pwrite-zero %.1f ms, then %.2f us per first header write\n",len>>20,(z1-z0)/1e3,(t1-t0)/n);
  unlink(argv[1]); return 0;}
