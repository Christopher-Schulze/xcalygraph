from typing import AsyncGenerator, Generator


class Request:
    def read(self):
        pass


class Reply:
    def read(self):
        pass


def flow(request: Request) -> Generator[Request, Reply, None]:
    reply = yield request
    reply.read()
    for _ in range(2):
        if reply:
            later = yield request
            later.read()


async def slow(request: Request) -> AsyncGenerator[Request, Reply]:
    reply = yield request
    reply.read()


def unknown(request):
    reply = yield request
    reply.read()
