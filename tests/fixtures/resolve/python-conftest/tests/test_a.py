import typing
if typing.TYPE_CHECKING:
    from conftest import Server

def test_a(server: "Server") -> None:
    server.go() # = go
