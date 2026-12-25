enum color { RED_ONE, GREEN_ONE };
void paint(enum color c) {
    switch (c) {
        case RED_ONE: break;
        case GREEN_ONE: break;
    }
    int x = GREEN_ONE;
    if (c == RED_ONE) return;
}
void local(void) { int RED_ONE = 3; use(RED_ONE); }
