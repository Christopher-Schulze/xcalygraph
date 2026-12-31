#include "net.h"
#define KB *(1 << 10)
struct state { int a; };
static int _checked(int a) UNUSED { //@checked
  return a;
}
int run(void *next, unsigned char z_const **rows) { //@run
  int size = 64 KB;
  struct state FAR *state = (struct state FAR *)next;
  net_close(state->a); //= close_unix close_win
  net_open("b", 2 KB); //= open_unix open_win
  net_wait(1); //= wait_linux wait_other
  net_kept(size); //= kept
  return 0;
}
void copy(void FAR *, const void FAR *, int);
enum kind {
  FIRST = 1,
  LAST = 2
  OLD_NAME(FIRST)
};
int after(void) { return _checked(run(0, 0)); } //= checked run
