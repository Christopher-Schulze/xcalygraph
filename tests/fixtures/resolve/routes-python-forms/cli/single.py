import typer

app = typer.Typer()


@app.command()
def main(name: str):
    pass


if __name__ == "__main__":
    app()
