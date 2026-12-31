<?php
namespace Shop;
interface FieldsInterface { public function low(): Hex; }
class Hex { public function toString(): string { return ''; } }
trait Deprecated {
    public function lowText(): string {
        return $this->fields->low()->toString();
    }
    public function own(): string { return $this->label(); }
}
class Uuid {
    use Deprecated;
    protected FieldsInterface $fields;
    public function label(): string { return ''; }
}
class Noise2 { public function low() {} public function toString() {} public function label() {} }
