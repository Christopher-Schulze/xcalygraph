<?php

namespace App\Controller;

use Symfony\Component\Routing\Attribute\Route;
use Symfony\Component\Security\Http\Attribute\IsGranted;

#[Route('/orders')]
#[IsGranted('ROLE_USER')]
class OrderController
{
    #[Route('/{id}', name: 'order_show', methods: ['GET', 'HEAD'])]
    public function show(int $id) {}

    #[Route(path: '/new')]
    public function create() {}

    public function helper() {}
}
