from flask import Flask

from flaskapp.views import Items

site = Flask(__name__)
site.add_url_rule("/items", view_func=Items.as_view("items"))
