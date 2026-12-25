from flask.views import MethodView

from flaskapp import app


@app.route("/about")
def about():
    pass


class Items(MethodView):
    def get(self):
        pass

    def delete(self):
        pass


def register():
    pass
