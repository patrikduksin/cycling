#include <assert.h>
#include <errno.h>
#include <string.h>
#include "lwip/sockets.h"
#include "tcp.h"

static const uint8_t ip[] = {192, 168, 4, 1};
static enum { OK, OPEN, FLAGS, REUSE, BIND, LISTEN, ACCEPT } fault;
static int opened, closed, last_closed;
static ssize_t result;

int lwip_socket(int domain, int type, int protocol)
{
    assert(domain == AF_INET && type == SOCK_STREAM && protocol == IPPROTO_TCP);
    opened++;
    return fault == OPEN ? -1 : 0;
}

int lwip_fcntl(int fd, int cmd, int flags)
{
    assert((fd == 0 || fd == 1) && cmd == F_SETFL && flags == O_NONBLOCK);
    return fault == FLAGS ? -1 : 0;
}

int lwip_setsockopt(int fd, int level, int option, const void *value, socklen_t len)
{
    assert(fd == 0 && level == SOL_SOCKET && option == SO_REUSEADDR);
    assert(len == sizeof(int) && *(const int *)value == 1);
    return fault == REUSE ? -1 : 0;
}

int lwip_bind(int fd, const struct sockaddr *addr, socklen_t len)
{
    const struct sockaddr_in *local = (const struct sockaddr_in *)addr;
    assert(fd == 0 && len == sizeof *local && local->sin_family == AF_INET);
    assert(local->sin_port == htons(80) && !memcmp(&local->sin_addr, ip, sizeof ip));
    return fault == BIND ? -1 : 0;
}

int lwip_listen(int fd, int backlog)
{
    assert(fd == 0 && backlog == 1);
    return fault == LISTEN ? -1 : 0;
}

int lwip_accept(int fd, struct sockaddr *addr, socklen_t *len)
{
    assert(fd == 0 && !addr && !len);
    return fault == ACCEPT ? -1 : 1;
}

int lwip_close(int fd)
{
    closed++;
    last_closed = fd;
    return 0;
}

ssize_t lwip_recv(int fd, void *bytes, size_t length, int flags)
{
    assert(fd == 1 && length == 4 && flags == MSG_DONTWAIT);
    if (result > 0) memcpy(bytes, "ab", result);
    return result;
}

ssize_t lwip_send(int fd, const void *bytes, size_t length, int flags)
{
    assert(fd == 1 && length == 4 && flags == MSG_DONTWAIT && !memcmp(bytes, "abcd", length));
    return result;
}

int main(void)
{
    assert(board_tcp_listen((uint8_t[4]){0}, 4, 80) < 0);
    assert(board_tcp_listen(ip, 3, 80) < 0 && opened == 0);
    for (fault = OPEN; fault <= LISTEN; fault++) {
        closed = 0;
        assert(board_tcp_listen(ip, 4, 80) < 0);
        assert(closed == (fault != OPEN) && last_closed == 0);
    }
    fault = OK;
    closed = 0;
    int listener = board_tcp_listen(ip, 4, 80);
    assert(listener == 0);
    fault = ACCEPT;
    assert(board_tcp_accept(listener) < 0 && closed == 0);
    fault = FLAGS;
    assert(board_tcp_accept(listener) < 0 && closed == 1 && last_closed == 1);
    fault = OK;
    int peer = board_tcp_accept(listener);
    assert(peer == 1);
    uint8_t bytes[] = "xxcd";
    result = 2;
    assert(board_tcp_read(peer, bytes, 4) == 2 && !memcmp(bytes, "abcd", 4));
    assert(board_tcp_write(peer, bytes, 4) == 2);
    result = -1;
    errno = EAGAIN;
    assert(board_tcp_read(peer, bytes, 4) == 0);
    errno = EWOULDBLOCK;
    assert(board_tcp_write(peer, bytes, 4) == 0);
    errno = ECONNRESET;
    assert(board_tcp_read(peer, bytes, 4) < 0 && board_tcp_write(peer, bytes, 4) < 0);
    result = 0;
    errno = EAGAIN;
    assert(board_tcp_read(peer, bytes, 4) < 0 && board_tcp_write(peer, bytes, 4) < 0);
    assert(board_tcp_read(peer, bytes, 0) == 0 && board_tcp_write(peer, bytes, 0) == 0);
    board_tcp_close(peer);
    assert(closed == 2 && last_closed == 1);
    board_tcp_close(listener);
    assert(closed == 3 && last_closed == 0);
}
