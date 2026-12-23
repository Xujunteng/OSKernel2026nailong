// SPDX-License-Identifier: GPL-3.0-only
// Alternate RAM file seeks and short memory device I/O in the same guest.
#include "a_wait_guest.h"
#define READ(fd,p,n) SYS(63,fd,p,n,0,0,0)
#define WRITE(fd,p,n) SYS(64,fd,p,n,0,0,0)
#define OPEN(p,flags) SYS(56,-100,p,flags,0600,0,0)
#define SEEK(fd,pos,mode) SYS(62,fd,pos,mode,0,0,0)
#define CLOSE(fd) CHECK(SYS(57,fd,0,0,0,0,0)==0)
#define REPLACE(fd,to) CHECK(SYS(24,fd,to,0,0,0,0)==(to))

void _start(void) {
    i64 file=OPEN("/tmp/la-device-check",0102|01000);
    i64 zero=OPEN("/dev/zero",0), sink=OPEN("/dev/null",1);
    CHECK(file>=0 && zero>=0 && sink>=0);
    i64 alias=SYS(23,file,0,0,0,0,0);
    CHECK(alias>=0);
    i64 mem=SYS(222,0,8192,3,0x22,-1,0);
    CHECK(mem>0);
    unsigned char *p=(unsigned char *)mem;
    for (int i=0;i<513;i++) p[i]=(unsigned char)(1+i%251);
    CHECK(WRITE(file,p,513)==513);
    CHECK(SEEK(alias,0,0)==0);
    for (int i=0;i<513;i++) {
        int len=(i%257)+1;
        unsigned char *buf=p+1024+(i%16);
        for (int j=-1;j<=len;j++) buf[j]=0xb9;
        CHECK(READ((i&1)?file:alias,buf,1)==1 && *buf==p[i]);
        CHECK(WRITE(sink,buf,len)==len && *buf==p[i]);
        CHECK(READ(zero,buf,len)==len);
        CHECK(buf[-1]==0xb9 && buf[len]==0xb9);
        for (int j=0;j<len;j++) CHECK(!buf[j]);
        CHECK(SEEK(alias,0,1)==i+1);
        CHECK(SYS(67,file,buf,1,512-i,0,0)==1 && *buf==p[512-i]);
    }
    CHECK(READ(alias,p,1)==0 && SEEK(file,0,1)==513);
    unsigned char *edge=p+4096;
    for (int j=-16;j<16;j++) edge[j]=0x6a;
    REPLACE(zero,alias);
    CHECK(READ(alias,edge-16,16)==16);
    CHECK(edge[-16]==0 && edge[-1]==0 && edge[0]==0x6a);
    CHECK(WRITE(alias,edge,1)==-9);
    CHECK(SYS(226,edge,4096,1,0,0,0)==0);
    edge[-1]=0x6a;
    CHECK(READ(alias,edge,1)==-14 && READ(alias,edge-1,2)==-14);
    CHECK(edge[-1]==0x6a && edge[0]==0x6a);
    REPLACE(sink,alias);
    CHECK(READ(alias,p,1)==-9 && WRITE(alias,edge,1)==1);
    CHECK(SYS(226,edge,4096,0,0,0,0)==0);
    CHECK(WRITE(alias,edge,1)==-14 && WRITE(alias,edge-1,2)==-14);
    REPLACE(file,alias);
    CHECK(SEEK(file,0,0)==0 && READ(alias,edge-1,1)==1 && edge[-1]==1);
    CHECK(SEEK(file,0,1)==1);
    CLOSE(alias);
    CHECK(READ(alias,p,1)==-9 && WRITE(alias,p,1)==-9);
    CLOSE(zero);
    CLOSE(sink);
    CLOSE(file);
    CHECK(SYS(215,p,8192,0,0,0,0)==0);
    SAY(ARCH " device I/O and shared RAM offsets passed\n");
    quit(0);
}
