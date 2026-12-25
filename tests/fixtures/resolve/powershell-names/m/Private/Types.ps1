enum Color { Red; Green }
class Person { [string]$Name; [void]Greet() {} }
class Cart {
    [Person]$Owner
    [void]Add([int]$n) { $this.Add($n, '') }
    [void]Add([int]$n, [string]$why) {}
}
class BigCart : Cart {
    BigCart() : base() { ([Cart]$this).Add(3) }
    [void]Add([int]$n) { }
}
