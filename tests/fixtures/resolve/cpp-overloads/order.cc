#include "order.h"

namespace shop {

int Order::Compare(const Slice& a, const Slice& b) const { return 0; }

struct File {
  Key smallest;
};

int ByKey(const Order* order, File* f1, const Key& last) {
  return order->Compare(f1->smallest, last);
}

int BySlice(const Order& order, const Slice& a, Slice b) {
  return order.Compare(a, b);
}

int ByText(const Order& order, const char* a, const char* b) {
  return order.Compare(a, b);
}

}  // namespace shop
