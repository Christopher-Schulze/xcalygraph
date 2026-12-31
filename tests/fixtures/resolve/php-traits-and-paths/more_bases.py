from typing import Dict, Mapping
class Row:
    def go(self): pass
class Rows(Mapping[str, Row]):
    def all(self):
        for key, row in self.items():
            row.go()  #= more_bases.py:3
class Decoy:
    def go(self): pass
class Base:
    def __new__(cls, *a):
        obj = object.__new__(cls)
        obj.a = a
        return obj
    def base(self): pass
class Leaf(Base):
    def __new__(cls, *a):
        return Base.__new__(cls, *a)
    def go(self): pass
def make(cls, *a):
    d = cls(*a)
    d.go()  #= more_bases.py:19
def run():
    make(Leaf, 1)
    Leaf(1).go()  #= more_bases.py:19 more_bases.py:16
