package shop;

import static shop.tools.Checks.*;

class Use {
    void run() {
        verify("a");
        trim("b");
    }

    void trim(String text) {}
}
