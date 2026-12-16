#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>
char *braid_command(const char *,const char *,const char *);
void braid_free(char *);
bool braid_send(const uint8_t *, size_t);
size_t braid_receive(uint8_t *,size_t);
