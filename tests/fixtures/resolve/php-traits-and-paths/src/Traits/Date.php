<?php
namespace Shop\Traits;
trait Date {
    use Creator;
    abstract public function only(): int;
    public function settings(array $a): static {
        $x = static::now();
        return $this;
    }
}
