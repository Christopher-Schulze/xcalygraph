import argparse

import click
import typer


@click.group()
def cli():
    pass


@cli.command(name="list")
def list_things():
    pass


@click.command()
def orphan():
    pass


cli.add_command(orphan, name="renamed")


def build(commands):
    first = commands.add_parser("first")
    first.set_defaults(func=run_first)
    second = commands.add_parser("second")
    second.set_defaults(func=run_second, run=False)


def run_first(args):
    pass


def run_second(args):
    pass


def main():
    parser = argparse.ArgumentParser(prog="shop")
    build(parser.add_subparsers())
    parser.parse_args()


if __name__ == "__main__":
    cli()
