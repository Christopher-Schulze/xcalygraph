import functools

from flask import Blueprint, g

bp = Blueprint("orders", __name__, url_prefix="/orders")
spare = Blueprint("spare", __name__)


def login_required(view):
    @functools.wraps(view)
    def wrapped(**kwargs):
        return view(**kwargs)

    return wrapped


@bp.before_request
def load_user():
    g.user = None


@bp.route("/<int:id>", methods=["GET", "DELETE"])
@login_required
def order(id):
    return ""


@bp.post("/")
def create():
    return ""


@spare.get("/ghost")
def ghost():
    return ""


@functools.lru_cache
def rate():
    return 1
