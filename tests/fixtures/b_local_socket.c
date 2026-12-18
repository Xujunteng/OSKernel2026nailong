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
    AF_UNIX = 1, AF_INET = 2, STREAM = 1, DGRAM = 2, SEQPACKET = 5, NONBLOCK = 0x800,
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

// Some freestanding compilers emit memset for aggregate initializers.
void *memset(void *dst, int value, unsigned long len) {
    volatile unsigned char *out = dst;
    while (len--) *out++ = (unsigned char)value;
    return dst;
}

// Linux LP64 msghdr and ancillary data. cmsg_len omits the alignment padding.
typedef struct { void *base; unsigned long len; } Iov;
typedef struct {
    void *name;
    unsigned int namelen;
    Iov *iov;
    unsigned long iovlen;
    void *control;
    unsigned long controllen;
    int flags;
} Msg;
typedef struct { unsigned long len; int level, type; } Cmsg;
typedef struct { Cmsg hdr; int fd[2]; } Rights;
typedef struct { Cmsg hdr; int pid; unsigned int uid, gid; } Credentials;
_Static_assert(sizeof(Iov) == 16 && sizeof(Msg) == 56 &&
               __builtin_offsetof(Msg, flags) == 48, "LP64 msghdr");
_Static_assert(sizeof(Cmsg) == 16 && sizeof(Rights) == 24 &&
               sizeof(Credentials) == 32, "LP64 control alignment");

enum {
    SOL_SOCKET = 1, SO_PASSCRED = 16, SCM_RIGHTS = 1, SCM_CREDENTIALS = 2,
    RIGHT_LEN = sizeof(Cmsg) + sizeof(int), CRED_LEN = sizeof(Cmsg) + 3 * sizeof(int),
    MSG_CTRUNC = 8, MSG_CMSG_CLOEXEC = 0x40000000,
    F_GETFD = 1, F_GETFL = 3, F_SETFL = 4, FD_CLOEXEC = 1, CLOEXEC = 0x80000,
    EBADF = 9, EFAULT = 14, EINVAL = 22, ENOTSOCK = 88, EMSGSIZE = 90
};

static i64 send_msg(int fd, Msg *msg) {
    return SYS(211,fd,msg,NOSIGNAL,0,0,0);
}

static i64 recv_msg(int fd, Msg *msg, int flags) {
    return SYS(212,fd,msg,flags | DONTWAIT,0,0,0);
}

static void inet_message_errors(void) {
    int fd = SYS(198,AF_INET,STREAM,0,0,0,0);
    CHECK(fd >= 0);
    unsigned char req[40] = {'l', 'o', [18] = '#'};
    CHECK(SYS(29,fd,0x8913,req,0,0,0) == 0); // SIOCGIFFLAGS
    CHECK((req[16] & 0x49) == 0x49 && req[17] == 0 && req[18] == '#');
    req[2] = 'x';
    CHECK(SYS(29,fd,0x8913,req,0,0,0) == -19);
    CHECK(SYS(29,fd,0x8913,-1,0,0,0) == -EFAULT);
    CHECK(SYS(29,1,0x8913,req,0,0,0) == -25); // ENOTTY
    Iov io = {"a", 1};
    Msg msg = {.iov = &io, .iovlen = 1};
    CHECK(send_msg(fd, &msg) == -EPIPE);
    CHECK(SYS(206,fd,"a",1,NOSIGNAL,0,0) == -EPIPE);
    CHECK(SYS(205,fd,0,0,0,0,0) == -ENOTCONN);
    // Only musl's wrapper normalizes its padding. The raw LP64 ABI
    // must reject a count whose upper word is nonzero.
    msg.iovlen |= 1UL << 32;
    CHECK(send_msg(fd, &msg) == -EMSGSIZE);
    close_fd(fd);
}

static void self_copy(void) {
    i64 pid = SYS(172,0,0,0,0,0,0);
    char out[5] = "....";
    Iov dst[] = {{out, 1}, {out+2, 2}};
    Iov src[] = {{"ab", 2}, {(void *)-1, 1}};
    CHECK(SYS(270,pid,dst,2,src,2,0) == 2);
    CHECK(out[0] == 'a' && out[1] == '.' && out[2] == 'b' && out[3] == '.');
    CHECK(SYS(270,pid,dst,2,src+1,1,0) == -EFAULT);
    CHECK(SYS(270,pid,src+1,1,src,1,0) == -EFAULT);
    CHECK(SYS(270,pid,-1,1,src,1,0) == -EFAULT);
    CHECK(SYS(270,pid,dst,1025,src,1,0) == -EINVAL);
    CHECK(SYS(270,pid,dst,2,src,1,1) == -EINVAL);
    CHECK(SYS(270,-1,dst,2,src,1,0) < 0);
}

static i64 send_control(int fd, void *control, unsigned long len) {
    Iov iov = {"!", 1};
    Msg msg = {.iov = &iov, .iovlen = 1, .control = control, .controllen = len};
    return send_msg(fd, &msg);
}

static int recv_control(int fd, void *control, unsigned long space,
                        unsigned long used, int flags) {
    char byte = 0;
    Iov iov = {&byte, 1};
    Msg msg = {.iov = &iov, .iovlen = 1, .control = control,
               .controllen = space, .flags = -1};
    return recv_msg(fd, &msg, 0) == 1 && byte == '!' &&
           msg.controllen == used && msg.flags == flags;
}

static int check_right(const Rights *r, int fd_flags) {
    CHECK(r->hdr.level == SOL_SOCKET && r->hdr.type == SCM_RIGHTS);
    CHECK(r->hdr.len == RIGHT_LEN && r->fd[0] >= 0);
    CHECK(SYS(25,r->fd[0],F_GETFD,0,0,0,0) == fd_flags);
    return r->fd[0];
}

// A nonblocking read distinguishes a queued writer (-EAGAIN) from its last close (EOF).
static i64 pipe_read(int reader) {
    char byte;
    return SYS(63,reader,&byte,1,0,0,0);
}

static void rights_peek(int a, int b, int kind) {
    int p[2];
    CHECK(SYS(59,p,NONBLOCK,0,0,0,0) == 0);
    Rights out = {{RIGHT_LEN, SOL_SOCKET, SCM_RIGHTS}, {p[1]}};
    Iov tx[] = {{"ab", 2}, {0, 0}, {"cd", 2}};
    Msg send = {.iov = tx, .iovlen = 3, .control = &out, .controllen = sizeof(out)};
    CHECK(send_msg(a, &send) == 4);
    close_fd(p[1]);
    // Force the old number to refer to a reader before installing any rights.
    CHECK(SYS(23,p[0],0,0,0,0,0) == p[1]);
    CHECK(pipe_read(p[0]) == -EAGAIN);

    char head = 0, tail[4] = {0, '#', 0, '#'};
    Iov rx[] = {{&head, 1}, {tail, 1}};
    char addr = '#';
    Msg msg = {.name = &addr, .namelen = 1, .iov = rx, .iovlen = 2};
    int record = kind == DGRAM;
    CHECK(recv_msg(b, &msg, PEEK | (record ? TRUNC : 0)) == (record ? 4 : 2));
    CHECK(head == 'a' && tail[0] == 'b' && tail[1] == '#');
    CHECK(msg.namelen == 0 && addr == '#');
    CHECK(msg.flags == (MSG_CTRUNC | (record ? TRUNC : 0)) && msg.controllen == 0);

    Rights peek = {.fd = {-1}}, taken = {.fd = {-1}};
    head = tail[0] = 0;
    rx[1].len = 3;
    msg.control = &peek;
    msg.controllen = sizeof(peek);
    CHECK(recv_msg(b, &msg, PEEK | MSG_CMSG_CLOEXEC) == 4);
    CHECK(head == 'a' && tail[0] == 'b' && tail[1] == 'c' && tail[2] == 'd' && tail[3] == '#');
    CHECK(msg.flags == MSG_CMSG_CLOEXEC && msg.controllen == sizeof(peek));
    int first = check_right(&peek, FD_CLOEXEC);

    head = tail[0] = 0;
    tail[1] = '#';
    rx[1].len = 1;
    msg.control = &taken;
    msg.controllen = sizeof(taken);
    CHECK(recv_msg(b, &msg, 0) == 2);
    CHECK(head == 'a' && tail[0] == 'b' && tail[1] == '#');
    CHECK(msg.flags == (record ? TRUNC : 0) && msg.controllen == sizeof(taken));
    int second = check_right(&taken, 0);
    CHECK(first != second);
    if (!record) {
        // A short stream read leaves the suffix, without a second copy of SCM_RIGHTS.
        CHECK(recv_msg(b, &msg, 0) == 2 && head == 'c' && tail[0] == 'd');
        CHECK(msg.flags == 0 && msg.controllen == 0);
    }
    empty(b);

    // The two new descriptors have separate fd flags but share file status and the pipe.
    CHECK(SYS(25,second,F_GETFL,0,0,0,0) == (1 | NONBLOCK));
    CHECK(SYS(25,first,F_SETFL,0,0,0,0) == 0);
    CHECK(SYS(25,second,F_GETFL,0,0,0,0) == 1);
    close_fd(first);
    CHECK(SYS(64,second,"w",1,0,0,0) == 1);
    CHECK(SYS(63,p[0],&head,1,0,0,0) == 1 && head == 'w');
    close_fd(second);
    CHECK(pipe_read(p[0]) == 0);
    close_fd(p[1]);
    close_fd(p[0]);
}

static void truncated_rights(int a, int b) {
    int p[2], q[2];
    CHECK(SYS(59,p,NONBLOCK | CLOEXEC,0,0,0,0) == 0);
    CHECK(SYS(59,q,NONBLOCK,0,0,0,0) == 0);
    Rights out = {{sizeof(Rights), SOL_SOCKET, SCM_RIGHTS}, {p[1], q[1]}};
    CHECK(send_control(a, &out, sizeof(out)) == 1);
    close_fd(p[1]);
    close_fd(q[1]);
    CHECK(pipe_read(p[0]) == -EAGAIN);
    CHECK(pipe_read(q[0]) == -EAGAIN);

    // CMSG_SPACE(4) has room for two ints. CMSG_LEN(4) admits exactly one.
    Rights in = {{0}, {-1, -1}};
    CHECK(recv_control(b, &in, RIGHT_LEN, RIGHT_LEN, MSG_CTRUNC));
    CHECK(in.fd[1] == -1);
    int writer = check_right(&in, 0);
    CHECK(pipe_read(q[0]) == 0);
    CHECK(pipe_read(p[0]) == -EAGAIN);
    close_fd(writer);
    CHECK(pipe_read(p[0]) == 0);
    close_fd(q[0]);
    close_fd(p[0]);
}

static void discarded_rights(int a, int b) {
    // Exercise each disposal path with an independent last writer.
    for (int i = 0; i < 3; ++i) {
        int p[2];
        CHECK(SYS(59,p,NONBLOCK,0,0,0,0) == 0);
        Rights out = {{RIGHT_LEN, SOL_SOCKET, SCM_RIGHTS}, {p[1]}};
        CHECK(send_control(a, &out, sizeof(out)) == 1);
        close_fd(p[1]);
        CHECK(pipe_read(p[0]) == -EAGAIN);
        if (i == 0) {
            CHECK(recv_control(b, 0, 0, 0, MSG_CTRUNC));
        } else if (i == 1) {
            char byte;
            CHECK(SYS(63,b,&byte,1,0,0,0) == 1 && byte == '!');
        } else {
            close_fd(b); // Unread control message.
        }
        CHECK(pipe_read(p[0]) == 0);
        close_fd(p[0]);
    }
}

static void check_passcred(int fd, int expected) {
    int value = -1;
    unsigned int len = sizeof(value);
    CHECK(SYS(209,fd,SOL_SOCKET,SO_PASSCRED,&value,&len,0) == 0);
    CHECK(len == sizeof(value) && value == expected);
}

static void check_cred(const Credentials *cred, i64 pid) {
    CHECK(cred->hdr.level == SOL_SOCKET && cred->hdr.type == SCM_CREDENTIALS);
    CHECK(cred->hdr.len == CRED_LEN && cred->pid == pid);
    CHECK(cred->uid == SYS(174,0,0,0,0,0,0) && cred->gid == SYS(176,0,0,0,0,0,0));
}

static void credentials(int a, int b) {
    int on = 1, off = 0;
    check_passcred(b, 0);
    CHECK(SYS(208,b,SOL_SOCKET,SO_PASSCRED,&on,1,0) == -EINVAL);
    CHECK(SYS(208,b,SOL_SOCKET,SO_PASSCRED,&on,sizeof(on),0) == 0);
    check_passcred(b, 1);
    check_passcred(a, 0);
    CHECK(send_control(a, 0, 0) == 1);
    CHECK(recv_control(b, 0, 0, 0, MSG_CTRUNC));

    Credentials self = {{CRED_LEN, SOL_SOCKET, SCM_CREDENTIALS},
                        SYS(172,0,0,0,0,0,0), SYS(174,0,0,0,0,0,0), SYS(176,0,0,0,0,0,0)};
    CHECK(send_control(a, &self, sizeof(self)) == 1);
    Credentials in = {0};
    CHECK(recv_control(b, &in, sizeof(in), sizeof(in), 0));
    check_cred(&in, self.pid);

    // Reap the sender before checking its PID, which differs from SO_PEERCRED.
    // The SCM_RIGHTS header follows the padded credentials record.
    int p[2];
    CHECK(SYS(59,p,NONBLOCK,0,0,0,0) == 0);
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        Rights out = {{RIGHT_LEN, SOL_SOCKET, SCM_RIGHTS}, {p[1]}};
        CHECK(send_control(a, &out, sizeof(out)) == 1);
        quit(0);
    }
    close_fd(p[1]);
    int status = -1;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && status == 0);
    CHECK(pipe_read(p[0]) == -EAGAIN);
    struct { Credentials cred; Rights rights; } both = {.rights.fd = {-1}};
    CHECK(recv_control(b, &both, sizeof(both), sizeof(both), 0));
    check_cred(&both.cred, child);
    int writer = check_right(&both.rights, 0);
    CHECK(pipe_read(p[0]) == -EAGAIN);
    close_fd(writer);
    CHECK(pipe_read(p[0]) == 0);
    close_fd(p[0]);

    CHECK(SYS(208,b,SOL_SOCKET,SO_PASSCRED,&off,sizeof(off),0) == 0);
    check_passcred(b, 0);
    CHECK(send_control(a, &self, sizeof(self)) == 1);
    CHECK(recv_control(b, &in, sizeof(in), 0, 0));
}

static void msg_errors(int a, int b) {
    int p[2];
    CHECK(SYS(59,p,NONBLOCK,0,0,0,0) == 0);
    char byte = 'x';
    Iov iov = {&byte, 1};
    Msg msg = {.iov = &iov, .iovlen = 1};
    CHECK(send_msg(-1, &msg) == -EBADF);
    CHECK(recv_msg(-1, &msg, 0) == -EBADF);
    CHECK(send_msg(p[1], &msg) == -ENOTSOCK);
    CHECK(recv_msg(p[0], &msg, 0) == -ENOTSOCK);
    CHECK(send_msg(a, 0) == -EFAULT);
    CHECK(recv_msg(b, 0, 0) == -EFAULT);
    msg.iovlen = 1025;
    CHECK(send_msg(a, &msg) == -EMSGSIZE);
    CHECK(recv_msg(b, &msg, 0) == -EMSGSIZE);
    msg.iovlen = 1;
    msg.iov = 0;
    CHECK(send_msg(a, &msg) == -EFAULT);
    CHECK(recv_msg(b, &msg, 0) == -EFAULT);
    CHECK(send_control(a, 0, sizeof(Rights)) == -EFAULT);

    // A bad second fd must roll back the first reference and queue no payload.
    Rights bad = {{sizeof(Rights), SOL_SOCKET, SCM_RIGHTS}, {p[1], -1}};
    CHECK(send_control(a, &bad, sizeof(bad)) == -EBADF);
    bad.hdr.len = sizeof(Cmsg) - 1;
    CHECK(send_control(a, &bad, sizeof(bad)) == -EINVAL);
    bad.hdr.len = sizeof(bad) + 1;
    CHECK(send_control(a, &bad, sizeof(bad)) == -EINVAL);
    bad.hdr.len = RIGHT_LEN;
    bad.hdr.type = SCM_CREDENTIALS;
    CHECK(send_control(a, &bad, sizeof(bad)) == -EINVAL);
    bad.hdr.type = 0x7fff;
    CHECK(send_control(a, &bad, sizeof(bad)) == -EINVAL);
    close_fd(p[1]);
    CHECK(pipe_read(p[0]) == 0);
    close_fd(p[0]);
    msg.iov = &iov;
    CHECK(recv_msg(b, &msg, 0) == -EAGAIN);
}

// Unconnected abstract sockets require msg_name on send and return the source on receive.
static void addressed_datagram(void) {
    typedef struct { unsigned short family; char zero, tag; int pid; } Address;
    int pid = SYS(172,0,0,0,0,0,0);
    Address from = {AF_UNIX, 0, 's', pid}, to = {AF_UNIX, 0, 'd', pid};
    int a = SYS(198,AF_UNIX,DGRAM | NONBLOCK,0,0,0,0);
    int b = SYS(198,AF_UNIX,DGRAM | NONBLOCK,0,0,0,0);
    CHECK(a >= 0 && b >= 0 && a != b);
    CHECK(SYS(200,a,&from,sizeof(from),0,0,0) == 0);
    CHECK(SYS(200,b,&to,sizeof(to),0,0,0) == 0);
    Iov tx = {"abc", 3};
    Msg send = {.name = &to, .namelen = sizeof(to), .iov = &tx, .iovlen = 1};
    CHECK(send_msg(a, &send) == 3);

    Address peer = {0};
    char buf[2] = {0, '#'};
    Iov rx = {buf, 1};
    Msg msg = {.name = &peer, .namelen = sizeof(peer), .iov = &rx, .iovlen = 1};
    CHECK(recv_msg(b, &msg, TRUNC) == 3);
    CHECK(msg.flags == TRUNC && buf[0] == 'a' && buf[1] == '#');
    CHECK(msg.namelen == sizeof(from) && peer.family == AF_UNIX);
    CHECK(peer.zero == 0 && peer.tag == from.tag && peer.pid == pid);
    empty(b);
    close_fd(a);
    close_fd(b);
}

typedef struct { Msg hdr; unsigned int msg_len; } Mmsg;
_Static_assert(sizeof(Mmsg) == 64 && __builtin_offsetof(Mmsg, msg_len) == 56, "LP64 mmsghdr");

static void stream_batch(void) {
    int sv[2];
    CHECK(SYS(199,AF_UNIX,STREAM | NONBLOCK,0,sv,0,0) == 0);
    // The first message crosses PIPE_BUF. Its tail must precede the next message.
    static char block[4096];
    Iov src[] = {{block, sizeof(block)}, {"A", 1}, {"B", 1}};
    Mmsg tx[2] = {0};
    tx[0].hdr.iov = src;
    tx[0].hdr.iovlen = 2;
    tx[1].hdr.iov = &src[2];
    tx[1].hdr.iovlen = 1;
    tx[1].msg_len = 99;
    CHECK(SYS(269,sv[0],tx,2,0,0,0) == 1);
    CHECK(tx[0].msg_len == sizeof(block) && tx[1].msg_len == 99);
    CHECK(SYS(63,sv[1],block,sizeof(block),0,0,0) == sizeof(block));
    empty(sv[1]);

    tx[0].hdr.iov = &src[1];
    tx[0].hdr.iovlen = 1;
    CHECK(SYS(269,sv[0],tx,2,0,0,0) == 2);
    CHECK(tx[0].msg_len == 1 && tx[1].msg_len == 1);
    CHECK(SYS(63,sv[1],block,2,0,0,0) == 2 && block[0] == 'A' && block[1] == 'B');
    close_fd(sv[0]);
    close_fd(sv[1]);
}

static void datagram_batch(void) {
    enum { MSG_WAITFORONE = 0x10000 };
    int sv[2];
    CHECK(SYS(199,AF_UNIX,DGRAM,0,sv,0,0) == 0);
    int a = sv[0], b = sv[1];
    char x[] = ".#", y[] = "..";
    Iov src[] = {{"abc", 3}, {"XY", 2}}, dst[] = {{x, 1}, {y, 2}};
    Mmsg tx[2] = {0}, rx[2] = {0};
    for (int i = 0; i < 2; ++i) {
        tx[i].hdr.iov = &src[i];
        rx[i].hdr.iov = &dst[i];
        tx[i].hdr.iovlen = rx[i].hdr.iovlen = 1;
    }
    CHECK(SYS(243,b,rx,2,DONTWAIT,0,0) == -EAGAIN);
    // The bad address must reach the syscall without a libc padding write.
    CHECK(SYS(243,b,-1,1,DONTWAIT,0,0) == -EFAULT);
    CHECK(SYS(243,b,rx,1,DONTWAIT,-1,0) == -EFAULT);
    CHECK(SYS(269,a,tx,2,0,0,0) == 2);
    CHECK(tx[0].msg_len == 3 && tx[1].msg_len == 2);
    i64 bad_time[2] = {0, 1000000000};
    CHECK(SYS(243,b,rx,2,DONTWAIT,bad_time,0) == -EINVAL);
    bad_time[0] = -1;
    bad_time[1] = 0;
    CHECK(SYS(243,b,rx,2,DONTWAIT,bad_time,0) == -EINVAL);
    CHECK(SYS(243,b,rx,2,DONTWAIT,0,0) == 2);
    CHECK(rx[0].msg_len == 1 && rx[0].hdr.flags == TRUNC && x[0] == 'a' && x[1] == '#');
    CHECK(rx[1].msg_len == 2 && rx[1].hdr.flags == 0 && y[0] == 'X' && y[1] == 'Y');

    // Only the first send succeeds. WAITFORONE must not block on the second slot.
    tx[1].hdr.iov = 0;
    tx[0].msg_len = tx[1].msg_len = 99;
    CHECK(SYS(269,a,tx,2,0,0,0) == 1);
    CHECK(tx[0].msg_len == 3 && tx[1].msg_len == 99);
    rx[0].msg_len = rx[1].msg_len = 99;
    x[0] = y[0] = 0;
    CHECK(SYS(243,b,rx,2,MSG_WAITFORONE | TRUNC,0,0) == 1);
    CHECK(rx[0].msg_len == 3 && x[0] == 'a' && x[1] == '#');
    CHECK(rx[1].msg_len == 99 && y[0] == 0);
    empty(b);

    tx[1].hdr.iov = &src[1];
    CHECK(SYS(269,a,tx,2,0,0,0) == 2);
    rx[1].hdr.iov = 0;
    x[0] = 0;
    CHECK(SYS(243,b,rx,2,DONTWAIT,0,0) == 1);
    CHECK(rx[0].msg_len == 1 && x[0] == 'a' && rx[1].msg_len == 99);
    int pending = 0; // The bad iovec pointer faults before the second dequeue.
    CHECK(SYS(29,b,0x541b,&pending,0,0,0) == 0 && pending == 2); // FIONREAD
    // A normal blocking batch waits for the second datagram, even when
    // the first was already available. A timed partial return keeps it.
    rx[1].hdr.iov = &dst[1];
    y[0] = x[0] = 0;
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        i64 delay[] = {0, 20000000};
        CHECK(SYS(101,delay,0,0,0,0,0) == 0);
        CHECK(SYS(64,a,"cd",2,0,0,0) == 2);
        quit(0);
    }
    i64 limit[] = {2, 0};
    CHECK(SYS(243,b,rx,2,0,limit,0) == 2);
    CHECK(rx[0].msg_len == 1 && x[0] == 'X' && y[0] == 'c' && y[1] == 'd');
    CHECK(limit[0] >= 0 && limit[0] < 2);
    int status = -1;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && status == 0);
    CHECK(SYS(64,a,"k",1,0,0,0) == 1);
    limit[0] = 0;
    limit[1] = 15000000;
    CHECK(SYS(243,b,rx,2,0,limit,0) == 1 && x[0] == 'k');
    CHECK(limit[0] == 0 && limit[1] == 0);
    close_fd(a);
    close_fd(b);
}

static void stream_right(int a, int b) {
    int sv[2];
    CHECK(SYS(199,AF_UNIX,STREAM | NONBLOCK,0,sv,0,0) == 0);
    Rights out = {{RIGHT_LEN, SOL_SOCKET, SCM_RIGHTS}, {sv[0]}}, in = {.fd = {-1}};
    CHECK(send_control(a, &out, sizeof(out)) == 1);
    close_fd(sv[0]);
    CHECK(SYS(23,a,0,0,0,0,0) == sv[0]); // Reuse the sender's fd number.
    CHECK(recv_control(b, &in, sizeof(in), sizeof(in), 0));
    int fd = check_right(&in, 0);
    char byte;
    CHECK(SYS(64,fd,"s",1,0,0,0) == 1);
    CHECK(SYS(63,sv[1],&byte,1,0,0,0) == 1 && byte == 's');
    close_fd(fd);
    CHECK(SYS(63,sv[1],&byte,1,0,0,0) == 0);
    close_fd(sv[0]);
    close_fd(sv[1]);
}

static void splice_right(int a, int b) {
    int p[2], q[2];
    CHECK(SYS(59,p,NONBLOCK,0,0,0,0) == 0);
    CHECK(SYS(59,q,NONBLOCK,0,0,0,0) == 0);
    Rights out = {{RIGHT_LEN, SOL_SOCKET, SCM_RIGHTS}, {p[1]}};
    CHECK(send_control(a, &out, sizeof(out)) == 1);
    close_fd(p[1]);
    CHECK(pipe_read(p[0]) == -EAGAIN);
    CHECK(SYS(76,b,0,q[1],0,1,2) == 1);
    CHECK(pipe_read(p[0]) == 0);
    char byte = 0;
    CHECK(SYS(63,q[0],&byte,1,0,0,0) == 1 && byte == '!');
    close_fd(p[0]);
    close_fd(q[0]);
    close_fd(q[1]);
}

static void unix_messages(int kind) {
    int sv[2];
    CHECK(SYS(199,AF_UNIX,kind | NONBLOCK,0,sv,0,0) == 0);
    int a = sv[0], b = sv[1];
    CHECK(a >= 0 && b >= 0 && a != b);
    rights_peek(a, b, kind);
    truncated_rights(a, b);
    credentials(a, b);
    msg_errors(a, b);
    if (kind == DGRAM) stream_right(a, b);
    if (kind == STREAM) splice_right(a, b);
    discarded_rights(a, b); // Closes b with a message queued.
    close_fd(a);
}

#ifdef MUSL_MESSAGES
// musl places int/socklen_t and a padding word in each LP64 length slot.
// Poison the padding to distinguish conversion from raw syscall forwarding.
extern i64 sendmsg(int, const Msg *, int);
extern int recvmmsg(int, Mmsg *, unsigned, unsigned, void *);
extern int *__errno_location(void);
#define FAULT(call) do { *__errno_location() = 0; \
    CHECK((call) == -1 && *__errno_location() == EFAULT); } while (0)

static void musl_messages(void) {
    int sv[2];
    CHECK(SYS(199,AF_UNIX,DGRAM,0,sv,0,0) == 0);
    const unsigned long poison = 0xfeedbeef00000000UL;
    int a = sv[0], b = sv[1];
    char out[] = "xyz", in[3] = {0};
    Iov tx = {out, 3}, rx = {in, 3};
    Rights cmsg = {{poison | RIGHT_LEN, SOL_SOCKET, SCM_RIGHTS}, {1}}, copied = {0};
    Msg send = {.iov = &tx, .iovlen = poison | 1,
                .control = &cmsg, .controllen = poison | sizeof(cmsg)};
    Mmsg recv = {.hdr = {.iov = &rx, .iovlen = poison | 1,
                         .control = &copied, .controllen = poison | sizeof(copied)}};
    FAULT(sendmsg(a,(Msg *)-1,0));
    FAULT(recvmmsg(b,(Mmsg *)-1,1,DONTWAIT,0));
    CHECK(sendmsg(a,&send,0) == 3);
    CHECK(send.iovlen == (poison | 1) && cmsg.hdr.len == (poison | RIGHT_LEN));
    CHECK(recvmmsg(b,&recv,1,DONTWAIT,0) == 1);
    CHECK(recv.msg_len == 3 && in[0] == 'x' && in[1] == 'y' && in[2] == 'z');
    CHECK(recv.hdr.iovlen == 1 && recv.hdr.controllen == sizeof(copied));
    close_fd(check_right(&copied, 0));

    // A partially readable input must fail before a send. A read-only
    // receive vector must fail before dequeue. A valid prefix still works.
    enum { CHUNK = 16384 };
    i64 base = SYS(222,0,CHUNK*2,3,0x22,-1,0);
    CHECK(base > 0);
    char *end = (char *)(base + CHUNK);
    CHECK(SYS(226,end,CHUNK,0,0,0,0) == 0);
    FAULT(sendmsg(a,(Msg *)(end-8),0));
    send.control = end-8;
    FAULT(sendmsg(a,&send,0));
    empty(b);
    FAULT(recvmmsg(b,(Mmsg *)(end-32),1,DONTWAIT,0));
    send.control = 0;
    send.controllen = poison;
    CHECK(sendmsg(a,&send,0) == 3);
    Mmsg *guard = (Mmsg *)end-1;
    guard->hdr = (Msg){.iov = &rx, .iovlen = poison | 1, .controllen = poison};
    CHECK(recvmmsg(b,guard,2,DONTWAIT,0) == 1 && guard->msg_len == 3);
    CHECK(SYS(226,base,CHUNK,1,0,0,0) == 0);
    CHECK(sendmsg(a,&guard->hdr,0) == 3);
    FAULT(recvmmsg(b,guard,1,DONTWAIT,0));
    CHECK(recvmmsg(b,&recv,1,DONTWAIT,0) == 1);
    empty(b);
    CHECK(SYS(215,base,CHUNK*2,0,0,0,0) == 0);
    close_fd(a);
    close_fd(b);
    SAY(ARCH " dynamic musl guarded messages passed\n");
}
#endif

void _start(void) {
#ifdef MUSL_MESSAGES
    musl_messages();
#endif
    self_copy();
    inet_message_errors();
    SAY(ARCH " checked message copies and TCP errors passed\n");
    multicast();
    unix_pair(DGRAM);
    SAY(ARCH " UNIX DGRAM passed\n");
    unix_pair(SEQPACKET);
    SAY(ARCH " UNIX SEQPACKET passed\n");
    unix_messages(STREAM);
    SAY(ARCH " UNIX STREAM sendmsg/recvmsg passed\n");
    unix_messages(DGRAM);
    addressed_datagram();
    SAY(ARCH " UNIX DGRAM sendmsg/recvmsg passed\n");
    stream_batch();
    datagram_batch();
    SAY(ARCH " UNIX DGRAM sendmmsg/recvmmsg passed\n");
    SAY(ARCH " local socket checks passed\n");
    quit(0);
}
