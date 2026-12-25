from fastapi import FastAPI

app = FastAPI()
sub = FastAPI()
app.mount("/sub", sub)


@sub.get("/items")
def items():
    pass


def show():
    pass


app.add_api_route("/show", show, methods=["POST"])
