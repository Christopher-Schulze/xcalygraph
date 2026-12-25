function Get-Order {
    param([Cart]$Cart)
    function Format-Row { 'inner' }
    Format-Row
    Read-Store
    $Cart.Add(1)
    $Cart.Add(1, 'x')
    $Cart.Owner.Greet()
    $unknown.Greet()
    & "Read-$kind"
    & $name
    SHOP\Set-Order
    [Color]::Red
    $x = "$(Read-Store)"
}
