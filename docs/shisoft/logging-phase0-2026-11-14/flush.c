// Cost of one durable write on fsdax: store N bytes, CLWB a flush range, SFENCE.
#define _GNU_SOURCE
#include <fcntl.h>
#include <immintrin.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#define REGION (64UL << 20)
#define CHUNK (512UL * 1024)
static uint64_t now(void){struct timespec t;clock_gettime(CLOCK_MONOTONIC,&t);return t.tv_sec*1000000000ULL+t.tv_nsec;}
static int cmp(const void*a,const void*b){uint64_t x=*(uint64_t*)a,y=*(uint64_t*)b;return x<y?-1:x>y;}
static void flush(char*p,size_t n){for(size_t o=0;o<n;o+=64)_mm_clwb(p+o);}
int main(int argc,char**argv){
  int fd=open(argv[1],O_RDWR|O_CREAT,0600); if(fd<0){perror("open");return 1;}
  if(ftruncate(fd,REGION)){perror("trunc");return 1;}
  char*m=mmap(0,REGION,PROT_READ|PROT_WRITE,MAP_SHARED_VALIDATE|MAP_SYNC,fd,0);
  if(m==MAP_FAILED){perror("mmap MAP_SYNC");return 1;}
  memset(m,0,REGION); flush(m,REGION); _mm_sfence();
  size_t writes[]={64,256,4096}; size_t flushes[]={0,CHUNK}; // 0 => flush only the written bytes
  const int iters=20000; uint64_t*s=malloc(iters*8);
  for(int w=0;w<3;w++)for(int f=0;f<2;f++){
    size_t wb=writes[w], fb=flushes[f]?flushes[f]:wb;
    for(int i=0;i<iters;i++){
      char*chunk=m+((size_t)(i%(REGION/CHUNK))*CHUNK); char*p=chunk+(i*wb)%(CHUNK-wb);
      uint64_t t0=now(); memset(p,i,wb); flush(fb==wb?p:chunk,fb); _mm_sfence(); s[i]=now()-t0;
    }
    qsort(s,iters,8,cmp);
    printf("write=%5zuB flush=%7zuB  p50=%7.2fus p99=%7.2fus\n",wb,fb,s[iters/2]/1e3,s[iters*99/100]/1e3);
  }
  munmap(m,REGION); close(fd); unlink(argv[1]); return 0;
}
