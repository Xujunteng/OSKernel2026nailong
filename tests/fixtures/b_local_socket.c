// SPDX-License-Identifier: GPL-3.0-only
// Freestanding RV64/LA64 probe. The syscall convention follows a_la_waits.c.
#ifdef __riscv
#define TRAP "ecall"
#define ARCH "RV"
#elif defined(__loongarch__)
#define TRAP "syscall 0"
#define ARCH "LA"
#else
#error "Expected RV64 or LA64"
#endif

typedef long i64;
static i64 call(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f) {
    register i64 x0 asm("a0") = a, x1 asm("a1") = b, x2 asm("a2") = c;
    register i64 x3 asm("a3") = d, x4 asm("a4") = e, x5 asm("a5") = f;
    register i64 nr asm("a7") = n;
    asm volatile(TRAP : "+r"(x0) : "r"(nr), "r"(x1), "r"(x2),
                 "r"(x3), "r"(x4), "r"(x5) : "memory");
    return x0;
}
#define SYS(n,a,b,c,d,e,f) call(n,(i64)(a),(i64)(b),(i64)(c),(i64)(d),(i64)(e),(i64)(f))
#define SAY(s) SYS(64,1,s,sizeof(s)-1,0,0,0)
static void quit(int status) {
    SYS(93,status,0,0,0,0,0);
    __builtin_unreachable();
}
#define STR1(n) #n
#define STR(n) STR1(n)
#define CHECK(c) do { if (!(c)) { \
    SAY(ARCH " local socket failed line " STR(__LINE__) " " #c "\n"); quit(1); \
} } while (0)

enum {
    AF_UNIX = 1, AF_INET = 2, DGRAM = 2, SEQPACKET = 5, NONBLOCK = 0x800,
    PEEK = 2, TRUNC = 0x20, DONTWAIT = 0x40, NOSIGNAL = 0x4000,
    JOIN = 42, LEAVE = 45, PORT = 40101, SPORT = 40102,
    EAGAIN = 11, EPIPE = 32, EADDRINUSE = 98, EADDRNOTAVAIL = 99,
    ENOTCONN = 107, ECONNREFUSED = 111
};

static void close_fd(i64 fd) {
    CHECK(SYS(57,fd,0,0,0,0,0) == 0);
}

static void empty(i64 fd) {
    char buf[16];
    CHECK(SYS(207,fd,buf,sizeof(buf),DONTWAIT,0,0) == -EAGAIN);
}

typedef struct {
    unsigned short family, port;
    unsigned int ip;
    unsigned char zero[8];
} Inet;
typedef struct {
    unsigned int interface;
    _Alignas(8) Inet group;
    unsigned char tail[112];
} GroupReq;
_Static_assert(sizeof(Inet) == 16 && sizeof(GroupReq) == 136, "LP64 group_req");
_Static_assert(__builtin_offsetof(GroupReq, group) == 8, "sockaddr_storage offset");

// Both targets are little-endian. Keep all wire addresses in network order.
#define ADDR(ip,port) { AF_INET, __builtin_bswap16(port), __builtin_bswap32(ip), {0} }
static const Inet any = ADDR(0, PORT);
static const Inet src = ADDR(0x7f000002, SPORT); // 127.0.0.2
static const Inet group_a = ADDR(0xef010203, PORT);
static const Inet group_b = ADDR(0xef010204, PORT);

static i64 udp(const Inet *local) {
    i64 fd = SYS(198,AF_INET,DGRAM,17,0,0,0);
    CHECK(fd >= 0);
    int one = 1;
    CHECK(SYS(208,fd,1,2,&one,sizeof(one),0) == 0); // SO_REUSEADDR
    CHECK(SYS(200,fd,local,sizeof(*local),0,0,0) == 0);
    return fd;
}

static i64 membership(i64 fd, int op, unsigned int index, const Inet *addr) {
    static GroupReq req;
    req.interface = index;
    req.group.family = AF_INET;
    req.group.ip = addr->ip;
    return SYS(208,fd,0,op,&req,sizeof(req),0);
}

static void send_group(i64 fd, const Inet *dst, const char *data, int len) {
    CHECK(SYS(206,fd,data,len,0,dst,sizeof(*dst)) == len);
}

static void receive_group(i64 fd, const char *expected, int len, int flags) {
    char buf[16];
    Inet peer = {0};
    unsigned int size = sizeof(peer);
    CHECK(SYS(207,fd,buf,sizeof(buf),flags | DONTWAIT,&peer,&size) == len);
    CHECK(size == sizeof(peer) && peer.family == AF_INET);
    CHECK(peer.ip == src.ip && peer.port == src.port);
    for (int i = 0; i < len; ++i) CHECK(buf[i] == expected[i]);
}

static void multicast(void) {
    i64 a = udp(&any);
    i64 b = udp(&any);
    i64 tx = udp(&src);
    CHECK(a != b && a != tx && b != tx);
    // The default interface and the explicit loopback index refer to the same link.
    CHECK(membership(a, JOIN, 0, &group_a) == 0);
    CHECK(membership(a, JOIN, 1, &group_a) == -EADDRINUSE);
    CHECK(membership(b, JOIN, 1, &group_a) == 0);
    CHECK(membership(b, JOIN, 0, &group_a) == -EADDRINUSE);
    CHECK(membership(b, LEAVE, 1, &group_b) == -EADDRNOTAVAIL);

    send_group(tx, &group_a, "first", 5);
    receive_group(a, "first", 5, PEEK);
    CHECK(membership(a, LEAVE, 1, &group_a) == 0);
    CHECK(membership(a, LEAVE, 0, &group_a) == -EADDRNOTAVAIL);
    send_group(tx, &group_a, "second", 6);
    // Leaving keeps the queued first record and filters subsequent traffic.
    receive_group(a, "first", 5, 0);
    empty(a);
    receive_group(b, "first", 5, 0);
    receive_group(b, "second", 6, 0);
    empty(b);

    CHECK(membership(a, JOIN, 1, &group_b) == 0);
    send_group(tx, &group_b, "other", 5);
    receive_group(a, "other", 5, 0);
    empty(a);
    empty(b);
    CHECK(membership(b, LEAVE, 0, &group_a) == 0);
    CHECK(membership(a, LEAVE, 1, &group_b) == 0);
    send_group(tx, &group_a, "nobody", 6);
    empty(a);
    empty(b);
    empty(tx);
    close_fd(tx);
    close_fd(b);
    close_fd(a);
    SAY(ARCH " UDP loopback groups passed\n");
}

static void unix_pair(int kind) {
    int sv[2] = {-1, -1};
    CHECK(SYS(199,AF_UNIX,kind | NONBLOCK,0,sv,0,0) == 0);
    int a = sv[0], b = sv[1];
    CHECK(a >= 0 && b >= 0 && a != b);
    int cred[3] = {-1, -1, -1};
    unsigned int credlen = sizeof(cred);
    CHECK(SYS(209,b,1,17,cred,&credlen,0) == 0);
    CHECK(credlen == sizeof(cred));
    CHECK(cred[0] == SYS(172,0,0,0,0,0,0));
    CHECK(cred[1] == SYS(175,0,0,0,0,0,0));
    CHECK(cred[2] == SYS(177,0,0,0,0,0,0));
    char buf[8] = {0};
    unsigned char peer[110];
    unsigned int size = sizeof(peer);
    empty(a);
    empty(b);
    CHECK(SYS(64,a,"abcdef",6,0,0,0) == 6);
    CHECK(SYS(206,a,"XY",2,NOSIGNAL,0,0) == 2);
    CHECK(SYS(64,b,"ok",2,0,0,0) == 2);
    CHECK(SYS(63,a,buf,sizeof(buf),0,0,0) == 2);
    CHECK(buf[0] == 'o' && buf[1] == 'k');

    // An unnamed sender supplies no address. Peeking must not drain the queue.
    CHECK(SYS(63,b,buf,0,0,0,0) == 0);
    buf[2] = '!';
    CHECK(SYS(207,b,buf,2,PEEK,peer,&size) == 2);
    CHECK(size == 0 && buf[0] == 'a' && buf[1] == 'b' && buf[2] == '!');
    buf[0] = buf[1] = 0;
    CHECK(SYS(207,b,buf,2,PEEK | TRUNC,0,0) == 6);
    CHECK(buf[0] == 'a' && buf[1] == 'b' && buf[2] == '!');
    buf[0] = buf[1] = 0;
    CHECK(SYS(207,b,buf,2,0,0,0) == 2);
    CHECK(buf[0] == 'a' && buf[1] == 'b' && buf[2] == '!');
    CHECK(SYS(207,b,buf,1,TRUNC,0,0) == 2);
    CHECK(buf[0] == 'X' && buf[1] == 'b');
    empty(b);

    CHECK(SYS(206,b,"",0,NOSIGNAL,0,0) == 0);
    CHECK(SYS(207,a,buf,sizeof(buf),PEEK,0,0) == 0);
    CHECK(SYS(207,a,buf,sizeof(buf),0,0,0) == 0);
    empty(a);
    CHECK(SYS(64,a,"end",3,0,0,0) == 3);
    close_fd(a);
    CHECK(SYS(63,b,buf,sizeof(buf),0,0,0) == 3);
    CHECK(buf[0] == 'e' && buf[1] == 'n' && buf[2] == 'd');
    if (kind == DGRAM) {
        empty(b);
        CHECK(SYS(206,b,"!",1,NOSIGNAL,0,0) == -ECONNREFUSED);
        CHECK(SYS(206,b,"!",1,NOSIGNAL,0,0) == -ENOTCONN);
    } else {
        CHECK(SYS(63,b,buf,sizeof(buf),0,0,0) == 0);
        CHECK(SYS(206,b,"!",1,NOSIGNAL,0,0) == -EPIPE);
    }
    close_fd(b);
}

void _start(void) {
    multicast();
    unix_pair(DGRAM);
    SAY(ARCH " UNIX DGRAM passed\n");
    unix_pair(SEQPACKET);
    SAY(ARCH " UNIX SEQPACKET passed\n");
    SAY(ARCH " local socket checks passed\n");
    quit(0);
}
