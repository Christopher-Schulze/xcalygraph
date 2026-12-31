#include "net.h"
void net_close(int id) { net_open("a", id); } //@close_unix
int net_open(const char *name, int mode) { return mode; } //@open_unix
#if defined(__linux__)
int net_wait(int id) { return id; } //@wait_linux
#else
int net_wait(int id) { return id + 1; } //@wait_other
#endif
int net_kept(int id) { return id; } //@kept
