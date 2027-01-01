#pragma once

#include <fcntl.h>
#include <netinet/in.h>
#include <sys/socket.h>

int lwip_socket(int domain, int type, int protocol);
int lwip_fcntl(int fd, int cmd, int flags);
int lwip_setsockopt(int fd, int level, int option, const void *value, socklen_t len);
int lwip_bind(int fd, const struct sockaddr *addr, socklen_t len);
int lwip_listen(int fd, int backlog);
int lwip_accept(int fd, struct sockaddr *addr, socklen_t *len);
ssize_t lwip_recv(int fd, void *bytes, size_t length, int flags);
ssize_t lwip_send(int fd, const void *bytes, size_t length, int flags);
int lwip_close(int fd);
