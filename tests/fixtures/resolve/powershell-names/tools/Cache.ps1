#!/usr/bin/env pwsh
# Keeps the rows of a run.
using namespace System.Collections.Generic
using module ./Rows.psm1

[CmdletBinding()]
param([string]$Root = $PSScriptRoot, [int]$Limit = 1)

$script:Rows = [List[Row]]::new()
$First, $second = 1, 2
$here = Join-Path $Root 'lib'
foreach ($name in 'one', 'two') { . (Join-Path $here "$name.ps1") }
. ([IO.Path]::Combine($PSScriptRoot, 'lib', 'three.ps1'))

<#
.SYNOPSIS
    Adds a row. And more.
.DESCRIPTION
    Not this.
#>
function Add-Row {
    [Alias('ar')]
    param(
        [Parameter(Mandatory, ValueFromPipeline = $true)]
        [ValidateSet('a', 'b')]
        [Row]$Row = [Row]::new('x'),
        $Limit
    )
    begin { $count = 0 }
    process {
        $script:Rows.Add($Row)
        $Rows[0].Show($Limit)
        $Row.Next.Show([Kind]::Wide, 1)
        [Row]::Parse("$($Row.Name) $first").Show()
        $Row | ForEach-Object { $_.Show() } | Where-Object { $_ -gt $second }
        Get-Row | Sort-Object { $_.Name } -Descending
        $all = @(Get-Row; Get-Row)
        if ($x -and (Test-One)) { Test-Two -Name ar } elseif (Test-Three) { } else { }
        switch -Regex ($Row.Name) { '^a' { Test-One; break } default { Test-Two } }
        $text = @"
Test-One $(Test-Three) "quoted"
"@
        & { Test-One } 2>&1 > $null
        try { Test-Two } catch [Broken], [System.Exception] { throw [Broken]::new('no') } finally { Test-Three }
        New-Object -TypeName Row -ArgumentList 'x'
        $made = New-Object Row 'x', 2
        $made.Show()
        ${function:Test-One}
        Get-Command Test-Two -ErrorAction SilentlyContinue
        $hash = @{ 'a' = Test-One; b = { Test-Two } }
        $value = $x ? (Test-One) : (Test-Two)
        ar $Row
        .\Cache.ps1 -Limit 3
        # Test-Three
        git commit -m 'Test-Three' --% Test-Three
    }
}
