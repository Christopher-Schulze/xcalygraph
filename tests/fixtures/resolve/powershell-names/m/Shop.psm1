$files = @(Get-ChildItem $PSScriptRoot\Public\*.ps1) + @(Get-ChildItem $PSScriptRoot\Private\*.ps1)
foreach ($f in $files) { . $f.FullName }
Set-Alias go Get-Order
