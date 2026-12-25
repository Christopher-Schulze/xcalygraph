import { Controller, Get, Injectable, Module, Post, RequestMethod } from '@nestjs/common';

@Injectable()
export class Loga {
  use(req, res, next) {}
}

@Controller({ path: 'cats-a', version: '1' })
export class Catsa {
  @Get()
  list() {}

  @Post()
  create() {}
}

@Controller()
export class Healtha {
  @Get('health')
  check() {}
}

@Module({ controllers: [Catsa, Healtha] })
export class AppModule {
  configure(consumer) {
    consumer.apply(Loga).forRoutes({ path: 'cats-a', method: RequestMethod.GET });
  }
}
