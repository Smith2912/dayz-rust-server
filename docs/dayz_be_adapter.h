/* Project-owned Windows x64 interface for a licensed adapter, not a vendor SDK.
 * Export these C names. All calls are synchronous on the game thread.
 * Pointers are borrowed only for the duration of each call. No exceptions
 * may cross the ABI. IPv4, ports and integers use host byte order. */
#pragma once
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
/* Successful open must mean the vendor service is ready. Supply the DayZ
 * client message ID here. Clean up internally on failed open. */
int32_t DayZBE_v1_open(uint16_t game_port, uint16_t query_port, uint32_t *client_eid);
/* Pump the SDK and check provider health. Return 1 on success for open,
 * tick, add and receive. Any other value fails closed. */
int32_t DayZBE_v1_tick(void);
int32_t DayZBE_v1_add(uint64_t request_id, uint64_t steam_id, uint32_t ipv4,
                      uint16_t port, const uint8_t *utf8_name, uint32_t name_len);
void DayZBE_v1_remove(uint64_t request_id);
int32_t DayZBE_v1_receive(uint64_t request_id, const uint8_t *frame, uint32_t len);
/* 0 empty, 1 new verified player proof, 2 kick, 3 send reliable game frame.
 * Set len to zero unless sending. Do not exceed capacity. No blocking. */
int32_t DayZBE_v1_poll(uint64_t *request_id, uint8_t *frame, uint32_t capacity, uint32_t *len);
void DayZBE_v1_close(void);
#ifdef __cplusplus
}
#endif
