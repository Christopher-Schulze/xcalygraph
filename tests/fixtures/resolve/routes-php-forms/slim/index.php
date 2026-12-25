<?php

use Slim\Factory\AppFactory;
use Slim\Routing\RouteCollectorProxy;

$app = AppFactory::create();
$app->group('/users', function (RouteCollectorProxy $group) {
    $group->group('/{id}', function (RouteCollectorProxy $group) {
        $group->get('/inner', 'show_user');
    });
    $group->get('/outer', 'list_users');
});

function show_user() {}
function list_users() {}

register_rest_route('shop/v1', '/orders', array(
    'methods' => array('GET', 'POST'),
    'callback' => 'show_user',
));
register_rest_route('shop/v1', '/edit', array(
    'methods' => WP_REST_Server::EDITABLE,
    'callback' => 'list_users',
));
