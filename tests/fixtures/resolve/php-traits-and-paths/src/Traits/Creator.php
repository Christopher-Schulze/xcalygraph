<?php
namespace Shop\Traits;
trait Creator {
    public static function now(): static {
        $i = new static();
        $i->settings([]);
        return $i;
    }
}
