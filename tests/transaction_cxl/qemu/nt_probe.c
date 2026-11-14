#define _GNU_SOURCE
#include <sys/mman.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
static void sf(void) {__asm__ volatile("sfence" ::: "memory");}
static void nti4(void *p,uint32_t v) {__asm__ volatile(".byte 0x0f,0xc3,0x07" :: "D"(p),"a"(v):"memory");}
static void nti8(void *p,uint64_t v) {__asm__ volatile(".byte 0x48,0x0f,0xc3,0x07" :: "D"(p),"a"(v):"memory");}
#define VECTOR_STORE(bytes) __asm__ volatile("vmovdqu (%1), %%ymm0; " bytes :: "D"(p),"S"(v):"ymm0","memory")
static void vector_store(unsigned form,void *p,const void *v) {
    switch(form) {
    case 0:__asm__ volatile("movq (%%rsi),%%mm0; .byte 0x0f,0xe7,0x07; emms" ::"D"(p),"S"(v):"mm0","memory");break;
    case 1:VECTOR_STORE(".byte 0x66,0x0f,0xe7,0x07");break;
    case 2:VECTOR_STORE(".byte 0x0f,0x2b,0x07");break;
    case 3:VECTOR_STORE(".byte 0x66,0x0f,0x2b,0x07");break;
    case 4:VECTOR_STORE(".byte 0xf3,0x0f,0x2b,0x07");break;
    case 5:VECTOR_STORE(".byte 0xf2,0x0f,0x2b,0x07");break;
    case 6:VECTOR_STORE(".byte 0xc5,0xf9,0xe7,0x07");break;
    case 7:VECTOR_STORE(".byte 0xc5,0xf8,0x2b,0x07");break;
    case 8:VECTOR_STORE(".byte 0xc5,0xf9,0x2b,0x07");break;
    case 9:VECTOR_STORE(".byte 0xc5,0xfd,0xe7,0x07");break;
    case 10:VECTOR_STORE(".byte 0xc5,0xfc,0x2b,0x07");break;
    case 11:VECTOR_STORE(".byte 0xc5,0xfd,0x2b,0x07");break;
    default:abort();
    }
}
static void masked_store(unsigned form,void *p,const void *v) {
    switch(form) {
    case 0:__asm__ volatile("movq (%%rsi),%%mm0; pcmpeqb %%mm1,%%mm1; .byte 0x0f,0xf7,0xc1; emms" ::"D"(p),"S"(v):"mm0","mm1","memory");break;
    case 1:__asm__ volatile("movdqu (%%rsi),%%xmm0; pcmpeqb %%xmm1,%%xmm1; .byte 0x66,0x0f,0xf7,0xc1" ::"D"(p),"S"(v):"xmm0","xmm1","memory");break;
    case 2:__asm__ volatile("vmovdqu (%%rsi),%%xmm0; vpcmpeqb %%xmm1,%%xmm1,%%xmm1; .byte 0xc5,0xf9,0xf7,0xc1" ::"D"(p),"S"(v):"xmm0","xmm1","memory");break;
    default:abort();
    }
}
int main(int argc,char **argv) {
    int fd=open("/dev/mem",O_RDWR);if(fd<0) {perror("devmem");return 1;}
    volatile unsigned char *p=mmap(NULL,8192,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0x110000000);
    if(p==MAP_FAILED) {perror("mmap");return 1;}
    if(argc>1 && !strcmp(argv[1],"recover")) {
        unsigned char expected[8192]={0};
        uint64_t first=0xaabbccdd11223344ULL,halves=0x0506070801020304ULL,word=0x1020304050607080ULL;
        memcpy(expected,&first,8);memcpy(expected+64,&halves,8);memcpy(expected+128,&word,8);
        const unsigned sizes[12]={8,16,16,16,4,8,16,16,16,32,32,32};
        for(unsigned i=0;i<12;i++)for(unsigned j=0;j<sizes[i];j++)expected[256+i*64+j]=(unsigned char)(i*17+j+1);
        memcpy(expected+4096,"NVDIMM_PFN_INFO",16);
        for(unsigned i=0;i<sizeof(expected);i+=8) {
            uint64_t want;memcpy(&want,expected+i,8);
            if(*(volatile uint64_t*)(p+i)!=want) {fprintf(stderr,"NT recovery mismatch at %u\n",i);return 1;}
        }
        puts("CXL_NT_RECOVER_PASS");return 0;
    }
    if(argc>1 && !strcmp(argv[1],"unaligned")) {
        nti8((void*)(p+1),0xabcdef);
        puts("CXL_NT_UNEXPECTED_UNALIGNED_SUCCESS");return 1;
    }
    _Alignas(64) unsigned char ram[64],data[32];
    memset(ram,0,sizeof(ram));memset(data,0x55,sizeof(data));
    for(unsigned i=0;i<3;i++) {
        memset(ram,0,sizeof(ram));masked_store(i,ram,data);sf();
        for(unsigned j=0;j<64;j++)if(ram[j]!=(j<(i?16:8)?0x55:0)) {
            fprintf(stderr,"RAM MASKMOV mismatch form=%u offset=%u\n",i,j);return 1;
        }
    }
    puts("CXL_NT_MASKED_RAM_PASS");fflush(stdout);
    if(argc>1) {
        int form=!strcmp(argv[1],"maskq")?0:!strcmp(argv[1],"maskdqu")?1:!strcmp(argv[1],"vmaskdqu")?2:-1;
        if(form>=0) {masked_store(form,(void*)(p+2048),data);puts("CXL_NT_UNEXPECTED_MASKED_SUCCESS");return 1;}
    }

    nti4(ram,0x11111111);nti8(ram,0x2222222222222222ULL);
    for(unsigned i=0;i<12;i++)vector_store(i,ram,data);
    sf();
    *(volatile uint32_t*)(p+4)=0xdeadbeef;nti4((void*)p,0x11223344);sf();
    *(volatile uint32_t*)p=0x77889900;nti4((void*)(p+4),0xaabbccdd);sf();
    nti4((void*)(p+64),0x01020304);nti4((void*)(p+68),0x05060708);sf();
    nti8((void*)(p+128),0x1020304050607080ULL);sf();
    for(unsigned i=0;i<12;i++) {
        volatile unsigned char *dest=p+256+i*64;
        for(unsigned j=0;j<32;j++)data[j]=(unsigned char)(i*17+j+1);
        *(volatile uint64_t*)(dest+48)=0xddddddddddddddddULL;
        vector_store(i,(void*)dest,data);sf();
    }
    nti8((void*)(p+4096),0x505f4d4d4944564eULL);
    nti8((void*)(p+4104),0x004f464e495f4e46ULL);sf();
    puts("CXL_NT_HOLD");fflush(stdout);
    for(;;)pause();
}
