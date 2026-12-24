from robot.api.deco import keyword, library


@library
class Anything:
    @keyword
    def marked_step(self):
        pass

    def unmarked_step(self):
        pass
