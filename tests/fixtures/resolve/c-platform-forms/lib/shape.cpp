#include "shape.h"
SHAPE_FN bool Shape::same(const Shape &other) const { return count() == other.count(); } //@same
int walk(Shape *shape) {
  struct Shape other{*shape};
  Bus bus;
  bus.connect<&sort<int>>();
  limit<int> = 2;
  shape->next()->same(*shape); //= next same
  return shape->value<int>(); //= value
}
struct Other { bool same(int a); int next(); int count(); int value(); };
