#import <Foundation/Foundation.h>

typedef int **IntPtr;

struct Buffer {
    int **rows;
};

static int **collect_rows(int **input) {
    int **local = input;
    return local;
}
