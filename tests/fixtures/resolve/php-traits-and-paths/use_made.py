from typing import Any, Callable, Generic, TypeVar, overload
T = TypeVar("T")
class lazy(Generic[T]):
    def __init__(self, fget: Callable[..., T]) -> None:
        self._fget = fget
    def __get__(self, obj: Any, type: Any = None) -> T:
        value = obj.__dict__.get(self._name)
        if value is None:
            value = self._fget(obj)
        return value
class Parts:
    def ref(self): pass
class Holder:
    @lazy
    def parts(self):
        """Text"""
        return Parts(self)
    @lazy
    def typed(self) -> Parts:
        return make()
    def use(self):
        self.parts.ref()  #= use_made.py:12
        self.typed.ref()  #= use_made.py:12
        p = self.parts
        p.ref()  #= use_made.py:12
class Base:
    @property
    def writer(self):
        raise NotImplementedError("subclass")
    def build(self):
        raise NotImplementedError
    def use(self):
        self.writer.ref()  #= use_made.py:12
        self.build().ref()  #= use_made.py:12 use_made.py:30 use_made.py:39
class A(Base):
    @property
    def writer(self):
        return Parts()
    def build(self): return Parts()
class Pkg(object):
    def __new__(cls, f):
        if f:
            kind = Dir
        else:
            kind = Zip
        return super(Pkg, cls).__new__(kind)
class Dir(Pkg):
    def close(self): pass
class Zip(Pkg):
    def close(self): pass
class One:
    def __new__(cls): return super().__new__(Two)
class Two(One):
    def close(self): pass
def pk(f):
    p = Pkg(f)
    p.close()  #= use_made.py:48 use_made.py:50
    o = One()
    o.close()  #= use_made.py:54
class Slide:
    @property
    def slide_id(self) -> int:
        part = self.holder  
        return part.slide_id(self)  #= use_made.py:69
    @property
    def holder(self):
        return Presentation()
class Presentation:
    def slide_id(self, p): pass
