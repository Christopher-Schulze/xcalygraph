from celery import Celery
from celery.schedules import crontab

app = Celery("shop")
app.conf.beat_schedule = {
    "nightly": {"task": "shop.tasks.cleanup", "schedule": crontab(hour=3)},
}
