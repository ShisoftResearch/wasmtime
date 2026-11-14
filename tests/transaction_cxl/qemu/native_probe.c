#define _GNU_SOURCE
#include <sys/mman.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <string.h>
static void wb(void *p) { __asm__ volatile(".byte 0x66,0x0f,0xae,0x30" :: "a"(p) : "memory"); }
static void opt(void *p) { __asm__ volatile(".byte 0x66,0x0f,0xae,0x38" :: "a"(p) : "memory"); }
static void flush(void *p) { __asm__ volatile(".byte 0x0f,0xae,0x38" :: "a"(p) : "memory"); }
static void sf(void) { __asm__ volatile(".byte 0x0f,0xae,0xf8" ::: "memory"); }
int main(int argc,char **argv) {
 int fd=open(argc>1?argv[1]:"/dev/mem",O_RDWR);
 if(fd<0) {perror("CXL open");return 1;}
 volatile uint64_t *p=mmap(NULL,2*1024*1024,PROT_READ|PROT_WRITE,MAP_SHARED,fd,argc>2?strtoull(argv[2],NULL,0):0);
 if(p==MAP_FAILED) {perror("mmap");return 1;}
 if(argc>3 && !strcmp(argv[3],"recover")) {
  uint64_t want0=strtoull(argv[4],NULL,0),want1=strtoull(argv[5],NULL,0);
  printf("RECOVER got=%016lx,%016lx expected=%016lx,%016lx\n",p[0],p[1],want0,want1);
  if(p[0]!=want0||p[1]!=want1)return 1;
  puts("CXL_NATIVE_RECOVER_PASS");return 0;
 }
 if(argc>3 && strcmp(argv[3],"instructions")) {
  puts("CXL_NATIVE_WAIT");fflush(stdout);
  if(getchar()!='G')return 1;
  p[0]=0xaabbccddeeff0011ULL;p[1]=0x112200ffeeddccbbULL;
  if(strcmp(argv[3],"write-unflushed"))wb((void*)p);
  if(!strcmp(argv[3],"write-fenced"))sf();
  puts("CXL_NATIVE_HOLD");fflush(stdout);
  for(;;)pause();
 }
 void *ram; if(posix_memalign(&ram,64,64))return 1;
 *(uint64_t*)ram=0xabab; wb(ram);opt(ram);flush(ram);sf();
 puts("RAM_FLUSH_DONE");fflush(stdout);
 p[0]=0x123456789abcdef0ULL;wb((void*)p);sf();
 p[8]=0x1122334455667788ULL;opt((void*)(p+8));sf();
 p[16]=0xfedcba9876543210ULL;flush((void*)(p+16));
 __asm__ volatile(".byte 0x0f,0xae,0xf0" ::: "memory");
 if(p[0]!=0x123456789abcdef0ULL||p[8]!=0x1122334455667788ULL||p[16]!=0xfedcba9876543210ULL)return 1;
 uint64_t old=0x123456789abcdef0ULL, value=0x0102030405060708ULL;
 __asm__ volatile("lock cmpxchgq %2,%1" : "+a"(old), "+m"(p[0]) : "r"(value) : "memory","cc");
 if(old!=0x123456789abcdef0ULL||p[0]!=value)return 1;
 wb((void*)p);sf();
 puts("CXL_NATIVE_BYTES_PASS");fflush(stdout);
 return 0;
}
