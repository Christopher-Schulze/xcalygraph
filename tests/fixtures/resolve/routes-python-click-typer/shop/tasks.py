import click


@click.group()
def task():
    pass


@task.command("cancel")
@click.option("--force", is_flag=True)
def cancel_task(force):
    pass
