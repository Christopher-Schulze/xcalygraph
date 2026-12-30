from shop.kinds import Page, Row, Setting, Special
from shop.run import Endpoint, called, checked, each, made, rebound, same, sell, unknown


def start(given):
    Endpoint(Setting()).run()
    each([Row(), Row()])
    rebound(Row())
    unknown(given)
    checked(Page())
    made(Special)
    called(sell, Page())


def one():
    same(Row()).open()


def two():
    same(Page()).open()
