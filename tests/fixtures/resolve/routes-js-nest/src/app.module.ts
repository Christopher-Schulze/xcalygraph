import { MiddlewareConsumer, Module, RequestMethod } from '@nestjs/common'
import { ArticleController } from './article.controller'
import { AuthMiddleware } from './auth'

@Module({ controllers: [ArticleController] })
export class AppModule {
  configure(consumer: MiddlewareConsumer) {
    consumer.apply(AuthMiddleware).forRoutes({ path: 'articles/:slug', method: RequestMethod.DELETE })
  }
}
