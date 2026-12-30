class Row:
    def run(self): ...


class Fox:
    def run(self): ...


def known():
    row = Row()
    row.run()


def replaced(all):
    row = Row()
    row = all["row"]
    row.run()


def both(flag):
    row = Row()
    if flag:
        row = Fox()
    row.run()


def perhaps(flag, all):
    row = Row()
    if flag:
        row = all["row"]
    row.run()


def inner():
    row = Row()
    return lambda row: row.run()


def same():
    row = Row()
    row = row.with_name("a")
    row.run()
