#pragma once

#include <stddef.h>
#include <stdint.h>

int32_t board_tcp_listen(const uint8_t *address, size_t length, uint16_t port);
int32_t board_tcp_accept(int32_t listener);
int32_t board_tcp_read(int32_t peer, uint8_t *bytes, size_t length);
int32_t board_tcp_write(int32_t peer, const uint8_t *bytes, size_t length);
void board_tcp_close(int32_t fd);
