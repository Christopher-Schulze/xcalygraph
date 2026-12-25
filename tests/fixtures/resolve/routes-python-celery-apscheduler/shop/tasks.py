from celery import shared_task


@shared_task
def cleanup():
    pass


@shared_task(name="mail.send")
def send_mail(to):
    pass


def signup():
    send_mail.delay("x")
