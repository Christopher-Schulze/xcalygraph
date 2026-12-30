<?php
namespace App;
class Setting {
  function layout() {}
  function scope() { return new Scope(); }
}
class Scope { function rules() {} }
class Decoy { function layout() {} function rules() {} function keep() {} }
class Page { function layout() {} }
function build($setting, $name = null) {
  fill($setting, $setting->scope());
  $setting->layout();
  $x = $setting;
  $x->layout();
}
function fill($setting, $scope) {
  $setting->layout();
  $scope->rules();
}
class Endpoint {
  private $setting;
  function __construct($setting, private $scope = null) {
    $this->setting = $setting;
  }
  function run() {
    build($this->setting);
    $this->setting->layout();
    $this->scope->rules();
    self::go(new Setting());
  }
  static function go($item) {
    $item->layout();
  }
}
function unknown($setting) { $setting->layout(); }
function rebound($setting) {
  $setting = other();
  $setting->layout();
}
function shadowed($setting) {
  $f = function ($setting) { $setting->layout(); };
}
function checked($item) {
  if ($item instanceof Page) { $item->layout(); return; }
  $item->layout();
}
function same($x) { return $x; }
function start($given) {
  $e = new Endpoint(new Setting(), new Scope());
  $e->run();
  unknown($given);
  rebound(new Setting());
  shadowed(new Setting());
  checked(new Page());
  checked(new Setting());
}
function one() { same(new Setting())->layout(); }
function two() { same(new Page())->layout(); }
