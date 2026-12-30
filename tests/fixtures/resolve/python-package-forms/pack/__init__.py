from .inner import *
def add(t, L=None):
    if L is None:
        inner.Loader.add(t)
def load(t, Loader):
    return Loader(t)
def load_given(t, Loader=Loader):
    return Loader(t)
