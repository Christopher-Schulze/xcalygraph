import sys
if sys.platform.startswith("win"):
    from .impl import console
    def enc(): return 1
else:
    def enc(): return 2
    def console(x): return None
def here():
    enc()  #= kit/compat.py:4 kit/compat.py:6
    return console(1)  #= kit/impl.py:4 kit/compat.py:7
try:
    from fastlib import speed
except ImportError:
    def speed(): pass
