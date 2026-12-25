import argparse


def main():
    parser = argparse.ArgumentParser(prog="shop")
    commands = parser.add_subparsers(dest="command")
    cancel = commands.add_parser("cancel", aliases=["stop"])
    cancel.add_argument("id")
    cancel.set_defaults(func=cancel_task)
    commands.add_parser("report")
    args = parser.parse_args()
    if args.command == "report":
        return report()
    return args.func(args)


def cancel_task(args):
    pass


def report():
    pass
