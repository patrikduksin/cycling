#include <errno.h>
#include <stdint.h>
#include <string.h>

#include "freertos/FreeRTOS.h"
#include "lwip/dns.h"
#include "lwip/sockets.h"
#include "lwip/tcpip.h"

// Only the main task touches the socket. The TCP/IP task publishes one
// answer under the same lock that invalidates outstanding callbacks.
static int fd = -1;
static struct sockaddr_in peer;
static portMUX_TYPE lock = portMUX_INITIALIZER_UNLOCKED;
static uintptr_t epoch;
static enum Lookup { IDLE, PENDING, READY, FAILED } lookup;
static char hostname[32];
static uint32_t address;

static void found(const char *name, const ip_addr_t *ip, void *token)
{
    portENTER_CRITICAL(&lock);
    if ((uintptr_t)token == epoch && lookup == PENDING) {
        if (ip && IP_IS_V4(ip) && !ip_addr_isany(ip)) {
            address = ip4_addr_get_u32(ip_2_ip4(ip));
            lookup = READY;
        } else {
            lookup = FAILED;
        }
    }
    portEXIT_CRITICAL(&lock);
}

static void resolve(void *token)
{
    char host[sizeof hostname];
    portENTER_CRITICAL(&lock);
    int current = (uintptr_t)token == epoch && lookup == PENDING;
    if (current) memcpy(host, hostname, sizeof host);
    portEXIT_CRITICAL(&lock);
    if (!current) return;

    ip_addr_t ip;
    err_t err = dns_gethostbyname_addrtype(host, &ip, found, token, LWIP_DNS_ADDRTYPE_IPV4);
    if (err != ERR_INPROGRESS) found(host, err == ERR_OK ? &ip : NULL, token);
}

void board_udp_close(void)
{
    portENTER_CRITICAL(&lock);
    epoch++;
    lookup = IDLE;
    portEXIT_CRITICAL(&lock);
    if (fd >= 0) lwip_close(fd);
    fd = -1;
}

static int open_peer(const char *host, uint16_t port)
{
    size_t len = strlen(host);
    if (len >= sizeof hostname) return -1;

    portENTER_CRITICAL(&lock);
    if (lookup == IDLE) {
        memcpy(hostname, host, len + 1);
        lookup = PENDING;
        void *token = (void *)epoch;
        portEXIT_CRITICAL(&lock);
        return tcpip_try_callback(resolve, token) == ERR_OK ? 0 : -1;
    }
    enum Lookup state = lookup;
    uint32_t ip = address;
    portEXIT_CRITICAL(&lock);
    if (state != READY) return state == FAILED ? -1 : 0;

    peer = (struct sockaddr_in){
        .sin_family = AF_INET, .sin_port = htons(port), .sin_addr.s_addr = ip,
    };
    fd = lwip_socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    if (fd < 0 || lwip_connect(fd, (struct sockaddr *)&peer, sizeof peer) < 0) return -1;
    return 1;
}

int32_t board_udp_send(const char *host, uint16_t port, const uint8_t *packet, size_t len)
{
    if (fd < 0) {
        int result = open_peer(host, port);
        if (result != 1) return result;
    }
    ssize_t n = lwip_send(fd, packet, len, MSG_DONTWAIT);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) return 0;
    return n == (ssize_t)len ? 1 : -1;
}

int32_t board_udp_receive(uint8_t *out, size_t len, uint8_t *matched)
{
    struct sockaddr_in from = {0};
    struct iovec iov = { .iov_base = out, .iov_len = len };
    struct msghdr msg = {
        .msg_name = &from, .msg_namelen = sizeof from, .msg_iov = &iov, .msg_iovlen = 1,
    };
    // lwIP recvmsg returns the full UDP length even when only the header fits.
    ssize_t n = lwip_recvmsg(fd, &msg, MSG_DONTWAIT);
    if (n < 0) return errno == EAGAIN || errno == EWOULDBLOCK ? -2 : -1;
    *matched = msg.msg_namelen == sizeof from && from.sin_family == AF_INET &&
               from.sin_port == peer.sin_port && from.sin_addr.s_addr == peer.sin_addr.s_addr;
    return n;
}
