#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <immintrin.h>
#ifndef MAP_SHARED_VALIDATE
#define MAP_SHARED_VALIDATE 0x03
#endif
#ifndef MAP_SYNC
#define MAP_SYNC 0x80000
#endif
static double now(){struct timespec t;clock_gettime(CLOCK_MONOTONIC,&t);return t.tv_sec*1e6+t.tv_nsec/1e3;}
int main(int argc,char**argv){
  const char*path=argv[1]; int mode=atoi(argv[2]); size_t blk=512*1024, n=512; size_t len=blk*n;
  int fd=open(path,O_RDWR|O_CREAT|O_TRUNC,0600); ftruncate(fd,len);
  if(mode==1) posix_fallocate(fd,0,len);
  char*p=mmap(0,len,PROT_READ|PROT_WRITE,MAP_SHARED_VALIDATE|MAP_SYNC,fd,0);
  if(p==MAP_FAILED){perror("mmap");return 1;}
  if(mode==2){ memset(p,0,len); for(size_t o=0;o<len;o+=64) _mm_clwb(p+o); _mm_sfence(); }
  double t0=now();
  for(size_t i=0;i<n;i++){ char*h=p+i*blk; memcpy(h,"0123456789abcdefghij",20); _mm_clwb(h); _mm_sfence(); }
  double t1=now();
  printf("mode %d: %.1f us per first header write\n",mode,(t1-t0)/n);
  unlink(path); return 0;}
