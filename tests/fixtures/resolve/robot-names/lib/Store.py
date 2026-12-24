from robot.api.deco import keyword, library, not_keyword
from time import sleep


def helper():
    pass


class Base:
    def inherited_step(self):
        pass


class Store(Base):
    def open_store(self):
        pass

    @keyword("Put ${count:\\d+} Items")
    def put(self, count):
        pass

    @keyword(name="Shut Down")
    def close_it(self):
        pass

    @not_keyword
    def not_exposed(self):
        pass

    def _hidden(self):
        pass

    def shared_name(self):
        pass
