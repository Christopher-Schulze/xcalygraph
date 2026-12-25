import typer

app = typer.Typer()
items = typer.Typer()
app.add_typer(items, name="items")


@items.command()
def add_item(name: str):
    pass


@app.callback()
def setup():
    pass
