static void net_close(int id) { }
static int net_wait(int id) { return 0; }
int run_copy(void) { net_close(1); return 0; }
