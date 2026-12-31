try:
    from fastlib import later
except ImportError:
    from kit.impl import raw as later
later = lambda: None
def uses():
    later()  #!
