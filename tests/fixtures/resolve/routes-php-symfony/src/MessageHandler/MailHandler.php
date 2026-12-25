<?php

namespace App\MessageHandler;

use Symfony\Component\Messenger\Attribute\AsMessageHandler;

#[AsMessageHandler]
class MailHandler
{
    public function __invoke(Mail $mail) {}
}

class Mail {}
