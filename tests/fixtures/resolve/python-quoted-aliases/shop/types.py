from typing import TYPE_CHECKING, Literal, Optional, Union

if TYPE_CHECKING:
    from .rows import Mode, Proxy, Url

Address = Union["Url", str]
Target = Optional["Proxy"]
Kind = Literal["Mode"]


def load(kind: Literal["Mode"]) -> None:
    pass
