#define _GNU_SOURCE
#include <sys/ioctl.h>
#include <linux/cxl_mem.h>
#include <fcntl.h>
#include <glob.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
static uint64_t read_number(const char *path) {
    FILE *file=fopen(path,"r"); unsigned long long value;
    if(!file || fscanf(file,"%llu",&value)!=1) {perror(path);exit(1);}
    fclose(file);return value;
}
static void command(int fd,unsigned id,void *output,unsigned size) {
    struct cxl_send_command cmd={.id=id,.out={.size=size,.payload=(uintptr_t)output}};
    if(ioctl(fd,CXL_MEM_SEND_COMMAND,&cmd)<0 || cmd.retval || cmd.out.size!=size) {
        fprintf(stderr,"CXL ioctl id=%u retval=%u size=%u expected=%u\n",id,cmd.retval,cmd.out.size,size);
        perror("CXL_MEM_SEND_COMMAND");exit(1);
    }
}
int main(void) {
    glob_t paths; char path[512]; uint8_t health[18],state;
    if(glob("/sys/bus/nd/devices/nmem*/cxl/dirty_shutdown",0,NULL,&paths) || paths.gl_pathc!=1) {
        fprintf(stderr,"Expected exactly one real Linux CXL dirty_shutdown attribute\n");return 1;
    }
    uint64_t dsc=read_number(paths.gl_pathv[0]);
    snprintf(path,sizeof(path),"%s",paths.gl_pathv[0]);
    char *end=path;while(*end)end++;while(end>path && *end!='/')end--;snprintf(end,4,"/id");
    uint64_t id=read_number(path);globfree(&paths);
    int fd=open("/dev/cxl/mem0",O_RDWR);
    if(fd<0) {perror("/dev/cxl/mem0");return 1;}
    command(fd,CXL_MEM_COMMAND_ID_GET_HEALTH_INFO,health,sizeof(health));
    command(fd,CXL_MEM_COMMAND_ID_GET_SHUTDOWN_STATE,&state,1);
    uint32_t count=(uint32_t)health[6]|((uint32_t)health[7]<<8)|((uint32_t)health[8]<<16)|((uint32_t)health[9]<<24);
    if(count!=dsc || state!=1 || !id) {fprintf(stderr,"Mailbox/sysfs health mismatch\n");return 1;}
    printf("CXL_HEALTH_OBSERVED {\"id\":%llu,\"dsc\":%llu,\"state\":%u,\"health_size\":18,\"shutdown_size\":1}\n",(unsigned long long)id,(unsigned long long)dsc,state);
    fflush(stdout);close(fd);
    if(getchar()!='S')return 1;
    puts("CXL_HEALTH_NORMAL_SHUTDOWN");return 0;
}
