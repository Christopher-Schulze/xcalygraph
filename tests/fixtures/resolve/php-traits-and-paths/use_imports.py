import kit as nx
from kit.compat import enc, console, speed
from kit.crypt import encrypt, Aes
from kit.impl import _norm as norm
from kit.tools.misc import *
def one(g):
    nx._clear(g)  #= kit/tools/misc.py:6
    nx.algo.groups.split(g)  #= kit/algo/groups/parts.py:1
    nx.groups.split(g)  #= kit/algo/groups/parts.py:1
    m = nx._Made()  #= kit/tools/misc.py:9
    m.go()  #= kit/tools/misc.py:10
def two():
    enc()  #= kit/compat.py:4 kit/compat.py:6
    console(2)  #= kit/impl.py:4 kit/compat.py:7
    speed()  #= kit/compat.py:14
    encrypt(1)  #= kit/crypt/a.py:1 kit/crypt/b.py:1 kit/crypt/c.py:1
    Aes().encrypt()  #= kit/crypt/a.py:2 kit/crypt/b.py:2 kit/crypt/c.py:2 kit/crypt/a.py:3 kit/crypt/b.py:3 kit/crypt/c.py:3
def _norm(x): return x
def three():
    return norm("a")  #= kit/impl.py:9
def four():
    _clear(1)  #= kit/tools/misc.py:6
    shown()  #= kit/tools/misc.py:7
def raw():
    from kit.impl import raw as f
    return f()  #= kit/impl.py:2
def pager(color):
    from kit.impl import pager
    color = 1
    return pager(color)  #= kit/impl.py:3
def plot():
    from kit.impl import plot
    return plot()  #= kit/impl.py:10
