class Store {
  open() {}
  part() { return new Part(); }
}
class Part {
  open() {}
}
class Decoy {
  open() {}
  part() {}
  use() {}
}
class Stack {
  use(x) {}
}
module.exports = { Store, Part, Decoy, Stack };
