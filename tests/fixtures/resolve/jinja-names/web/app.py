from flask import Flask, render_template

app = Flask(__name__)


@app.template_filter("money")
def format_money(value):
    return f"{value:.2f}"


def is_vip(user):
    return user.vip


app.jinja_env.tests["vip"] = is_vip


def asset(path):
    return "/static/" + path


@app.get("/")
def home():
    return render_template("home.html", user=None, asset=asset, title="Home")


@app.get("/page/<name>")
def page(name):
    return render_template(name + ".html")


def note():
    return "home.html"
