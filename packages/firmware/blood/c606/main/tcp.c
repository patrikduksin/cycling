#include "tcp.h"

#include <errno.h>
#include <string.h>
#include "lwip/sockets.h"

int32_t board_tcp_listen(const uint8_t *address, size_t length, uint16_t port)
{
    struct sockaddr_in local = { .sin_family = AF_INET, .sin_port = htons(port) };
    if (length != sizeof local.sin_addr.s_addr) return -1;
    memcpy(&local.sin_addr.s_addr, address, length);
    if (local.sin_addr.s_addr == INADDR_ANY) return -1;

    int fd = lwip_socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (fd < 0) return -1;
    int reuse = 1;
    if (lwip_fcntl(fd, F_SETFL, O_NONBLOCK) < 0 ||
        lwip_setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof reuse) < 0 ||
        lwip_bind(fd, (struct sockaddr *)&local, sizeof local) < 0 ||
        lwip_listen(fd, 1) < 0) {
        lwip_close(fd);
        return -1;
    }
    return fd;
}

int32_t board_tcp_accept(int32_t listener)
{
    int fd = lwip_accept(listener, NULL, NULL);
    if (fd < 0) return -1;
    if (lwip_fcntl(fd, F_SETFL, O_NONBLOCK) < 0) {
        lwip_close(fd);
        return -1;
    }
    return fd;
}

static int32_t progress(ssize_t n)
{
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) return 0;
    return n > 0 ? n : -1;
}

int32_t board_tcp_read(int32_t peer, uint8_t *bytes, size_t length)
{
    return length ? progress(lwip_recv(peer, bytes, length, MSG_DONTWAIT)) : 0;
}

int32_t board_tcp_write(int32_t peer, const uint8_t *bytes, size_t length)
{
    return length ? progress(lwip_send(peer, bytes, length, MSG_DONTWAIT)) : 0;
}

void board_tcp_close(int32_t fd)
{
    lwip_close(fd);
}
