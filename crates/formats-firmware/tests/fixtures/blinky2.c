/* Tiny Cortex-M4 firmware used as a formats-firmware test fixture. */
#include <stdint.h>
#define GPIOA_ODR (*(volatile uint32_t *)0x48000014u)
extern uint32_t _estack;
__attribute__((used)) static const char banner[] = "theuth blinky firmware v1.3 with extra logging";
uint32_t counter;
const char *volatile banner_ptr = banner;
void log_event(uint32_t e);
uint32_t lookup[128] = {1, 2, 3, 5, 8, 13, 21, 34, 55, 89};
static void delay(uint32_t n) { while (n--) { __asm__ volatile("nop"); } }
uint32_t checksum(const char *s) { uint32_t h = 2166136261u; while (*s) { h = (h ^ (uint8_t)*s++) * 16777619u; } return h; }
void toggle_led(void) { GPIOA_ODR ^= 1u << 5; counter++; }
int main(void) {
    uint32_t h = checksum(banner_ptr);
    for (;;) { toggle_led(); log_event(h); delay(lookup[counter & 63] + (h & 7)); }
}
void Reset_Handler(void) { main(); }
void log_event(uint32_t e) { lookup[e & 127] += e * 3u; counter += e; }
void Default_Handler(void) { for (;;) {} }
__attribute__((section(".isr_vector"), used))
void (*const vectors[16])(void) = { (void (*)(void))&_estack, Reset_Handler, Default_Handler, Default_Handler };
