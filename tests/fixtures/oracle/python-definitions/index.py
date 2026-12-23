import definitions
from definitions import (
    Target,
    make,
)
from typing import overload


def caller() -> Target:
    return make()


@overload
def read(value: int) -> int: ...
@overload
def read(value: str) -> str: ...
def read(value):
    return make()


def reader():
    return read(1)
