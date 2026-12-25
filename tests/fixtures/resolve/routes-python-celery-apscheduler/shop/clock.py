from apscheduler.schedulers.blocking import BlockingScheduler

from shop.tasks import signup

scheduler = BlockingScheduler()
scheduler.add_job(signup, "interval", minutes=5)


@scheduler.scheduled_job("cron", hour=4)
def report():
    pass
