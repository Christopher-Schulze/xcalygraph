#include "net.h"
void net_close(int id) { net_wait(id); } //@close_win
int net_open(const char *name, int flags) { return flags; } //@open_win
static int net_kept(int id) { return id; }
