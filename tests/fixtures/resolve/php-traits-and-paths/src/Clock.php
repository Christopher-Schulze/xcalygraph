<?php
namespace Shop;
interface ClockInterface {
    public static function now(): static;
    public function settings(array $a): static;
    public function only(): int;
}
class Clock implements ClockInterface {
    use Traits\Date;
    public function only(): int { return 1; }
}
class LateClock extends Clock {}
final class Other implements ClockInterface {
    public static function now(): static { return new static(); }
    public function settings(array $a): static { return $this; }
    public function only(): int { return 1; }
    public function label(): string { return ''; }
}
function run(ClockInterface $any): void {
    Clock::now();
    $c = Clock::now();
    $c->settings([]);
    $c->only();
    LateClock::now()->settings([]);
    $d = new Clock();
    $d->settings([]);
}
