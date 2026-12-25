from flask import Flask

from shop.orders import bp


def create_app():
    app = Flask(__name__)
    app.register_blueprint(bp, url_prefix="/api")
    app.add_url_rule("/health", view_func=health)
    return app


def health():
    return "ok"
