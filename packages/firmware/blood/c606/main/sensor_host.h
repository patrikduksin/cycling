#pragma once

#include <stdbool.h>

// Only these lifecycle calls cross the two independently configured SDKs.
int vana_sensor_init(void);
void vana_sensor_run(void);
int vana_sensor_stop(void);
int vana_sensor_deinit(void);
bool vana_sensor_busy(void);
int vana_sensor_ready(void);
