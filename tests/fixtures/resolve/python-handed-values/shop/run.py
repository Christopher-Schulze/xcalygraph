def build(setting, *, scope):
    fill(setting, scope)
    setting.layout()


def fill(setting, scope=None):
    setting.layout()
    scope.rules()
    part = setting.scope()
    part.rules()


class Endpoint:
    def __init__(self, setting, name=None):
        self.setting = setting
        self.name = name

    def run(self):
        build(self.setting, scope=self.setting.scope())
        self.setting.layout()


def same(value):
    return value


def each(rows):
    for row in rows:
        row.open()


def rebound(row):
    row = row.page()
    row.open()


def unknown(row):
    row.open()


def checked(item):
    if isinstance(item, str):
        return
    item.open()


def made(kind):
    kind().open()


def called(action, row):
    action(row)


def sell(row):
    row.open()
