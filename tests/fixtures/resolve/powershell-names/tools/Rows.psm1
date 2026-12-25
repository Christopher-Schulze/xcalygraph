enum Kind { Wide = 1; Small }
class Broken : System.Exception {
    Broken([string]$text) : base($text) { }
}
class Row : System.IComparable {
    [string]$Name
    [Row]$Next
    hidden [Kind]$kind = [Kind]::Small
    static [int]$Count = 0
    Row([string]$name) { $this.Name = $name; [Row]::Count++ }
    Row([string]$name, [int]$size) : base() { }
    [int]CompareTo([object]$other) { return 0 }
    [void]Show() { $this.Show([Kind]::Wide, 0) }
    [void]Show([int]$limit) { }
    [void]Show([Kind]$kind, [int]$limit = 1) { }
    [void]Show([string]$text, [int]$limit) { }
    static [Row]Parse([string]$text) { return [Row]::new($text) }
}
function Get-Row { [OutputType([Row])] param() }
function Hide-Row { }
Export-ModuleMember -Function Get-Row
