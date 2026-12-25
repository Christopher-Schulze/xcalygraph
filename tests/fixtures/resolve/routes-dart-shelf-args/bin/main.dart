import 'package:args/command_runner.dart';
import 'package:shelf/shelf.dart';
import 'package:shelf_router/shelf_router.dart';

void main(List<String> args) {
  final app = Router();
  app.mount('/api/', Orders().router.call);
  const Pipeline().addMiddleware(auth).addHandler(app.call);
  CommandRunner('shop', 'Shop')
    ..addCommand(CancelCommand())
    ..run(args);
}

Handler auth(Handler inner) => inner;

class Orders {
  Router get router {
    final router = Router();
    router.get('/orders/<id>', _show);
    return router;
  }

  Response _show(Request request, String id) => Response.ok('');
}

class CancelCommand extends Command {
  @override
  final name = 'cancel';
  @override
  final description = 'Cancel';
  @override
  void run() {}
}

class GhostCommand extends Command {
  @override
  final name = 'ghost';
  @override
  void run() {}
}
