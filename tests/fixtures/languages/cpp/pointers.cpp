typedef int **IntPtr;

class Table {
public:
    int **find(int **p);
private:
    int **rows_;
};

int **Table::find(int **p) {
    int **cursor = p;
    return cursor;
}

int *&alias(int *&slot) {
    return slot;
}
