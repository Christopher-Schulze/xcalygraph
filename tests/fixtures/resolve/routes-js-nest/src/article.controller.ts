import { Controller, Delete, Get, UseGuards } from '@nestjs/common'
import { Cron } from '@nestjs/schedule'
import { RolesGuard } from './auth'

@Controller('articles')
@UseGuards(RolesGuard)
export class ArticleController {
  @Get()
  findAll() {}

  @Delete(':slug')
  remove() {}

  @Cron('0 3 * * *')
  cleanup() {}

  helper() {}
}

@Controller('ghosts')
export class GhostController {
  @Get()
  ghost() {}
}
