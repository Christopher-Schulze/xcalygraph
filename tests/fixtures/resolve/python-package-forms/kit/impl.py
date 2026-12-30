from typing import overload
def raw(): pass
def pager(color): pass
def console(x): pass
@overload
def _norm(a: None) -> None: ...
@overload
def _norm(a: str) -> str: ...
def _norm(a): return a
class plot:
    pass
