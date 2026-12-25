Import-Module "$PSScriptRoot/../m/Shop.psd1" -Force
BeforeAll {
    function Get-Date { 'fake' }
    function Read-Fixture { }
}
Describe 'orders' {
    It 'reads' { go; Read-Fixture; so }
    It 'private is hidden' { Read-Store }
    InModuleScope Shop { It 'sees it' { Read-Store; Mock Get-Order {} } }
}
