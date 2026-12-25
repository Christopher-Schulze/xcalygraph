import click

from shop.tasks import task


@click.group()
def cli():
    pass


cli.add_command(task)


@cli.command()
def sync_all_cmd():
    pass


@click.command()
def ghost():
    pass
