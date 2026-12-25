import { Controller, Get, Injectable, Module, Post, RequestMethod } from '@nestjs/common';

@Injectable()
export class Logb {
  use(req, res, next) {}
}

@Controller({ path: 'cats-b', version: '1' })
export class Catsb {
  @Get()
  list() {}

  @Post()
  create() {}
}

@Controller()
export class Healthb {
  @Get('health')
  check() {}
}

@Module({ controllers: [Catsb, Healthb] })
export class AppModule {
  configure(consumer) {
    consumer.apply(Logb).forRoutes({ path: 'cats-b', method: RequestMethod.GET });
  }
}
