class Row:
    def open(self):
        pass

    def page(self):
        return Page()


class Page:
    def open(self):
        pass


class Special(Row):
    def open(self):
        pass


class Setting:
    def layout(self):
        pass

    def scope(self):
        return Scope()


class Scope:
    def rules(self):
        pass


class Decoy:
    def layout(self):
        pass

    def rules(self):
        pass

    def open(self):
        pass
