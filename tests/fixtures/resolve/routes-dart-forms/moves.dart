abstract class Command {
  void run();
}

class MoveCommand extends Command {
  final name = 'Move';

  @override
  void run() {}
}
