<?php

use App\Auth;
use App\Orders;
use Slim\Factory\AppFactory;
use Slim\Routing\RouteCollectorProxy;

$app = AppFactory::create();
$app->group('/api', function (RouteCollectorProxy $group) {
    $group->get('/orders/{id}', Orders::class . ':show');
    $group->map(['PUT', 'PATCH'], '/orders/{id}', [Orders::class, 'update']);
})->add(Auth::class);
$app->getContainer()->get('settings');
$app->run();
