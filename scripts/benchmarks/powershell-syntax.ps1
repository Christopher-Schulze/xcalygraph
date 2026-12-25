<#
Syntax trees of PowerShell sources by the parser of PowerShell itself; no source is executed.

Usage: pwsh -NoProfile -NonInteractive -File powershell-syntax.ps1 ROOT
  Writes one JSON line per .ps1, .psm1 and .psd1 file below ROOT to stdout:
  {"path", "errors", "tree"} with nodes {"k" kind, "l" line, "e" last line, "o" offset, "p" end
  offset, own values such as "Name" or "Value", and the child nodes under their property names}.
  The first line holds the names that PowerShell brings along: {"commands": [...]}.
Used by powershell-calls.py.
#>
param([Parameter(Mandatory)][string]$Root)

$ErrorActionPreference = 'Stop'
$commands = (Get-Command -CommandType Cmdlet, Alias, Function).Name
# `using module` and `Import-DscResource` look modules up while parsing: there are none to find.
$env:PSModulePath = ''

Add-Type -TypeDefinition @'
using System;
using System.Collections;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Management.Automation;
using System.Management.Automation.Language;
using System.Reflection;
using System.Text.Json;

public static class SyntaxWriter
{
    static readonly ConcurrentDictionary<Type, PropertyInfo[]> Known = new();

    static PropertyInfo[] Properties(Type type) => Known.GetOrAdd(type, found => found.GetProperties()
        .Where(property => property.GetIndexParameters().Length == 0
            && property.Name is not ("Parent" or "Extent" or "StaticType" or "ErrorPosition"))
        .ToArray());

    static void Value(Utf8JsonWriter json, string name, object value)
    {
        switch (value)
        {
            case Ast node: json.WritePropertyName(name); Node(json, node); break;
            case ITypeName type: json.WriteString(name, type.FullName); break;
            case VariablePath path: json.WriteString(name, path.UserPath); break;
            case Token token: json.WriteString(name, token.Text); break;
            case string text: json.WriteString(name, text); break;
            case bool flag: if (flag) json.WriteBoolean(name, true); break;
            case Enum choice: json.WriteString(name, choice.ToString()); break;
            case int number: json.WriteNumber(name, number); break;
            case IEnumerable list:
                var items = list.Cast<object>().ToList();
                if (items.Count == 0) break;
                json.WriteStartArray(name);
                foreach (var item in items) Item(json, item);
                json.WriteEndArray();
                break;
        }
    }

    static void Item(Utf8JsonWriter json, object item)
    {
        if (item is Ast node) { Node(json, node); return; }
        // `Tuple<condition, body>` of `if`, `switch` and hash tables.
        json.WriteStartArray();
        foreach (var part in item.GetType().GetProperties().Where(part => part.Name.StartsWith("Item")))
            if (part.GetValue(item) is Ast child) Node(json, child);
        json.WriteEndArray();
    }

    static void Node(Utf8JsonWriter json, Ast node)
    {
        json.WriteStartObject();
        json.WriteString("k", node.GetType().Name.Replace("Ast", ""));
        json.WriteNumber("l", node.Extent.StartLineNumber);
        json.WriteNumber("e", node.Extent.EndLineNumber);
        json.WriteNumber("o", node.Extent.StartOffset);
        json.WriteNumber("p", node.Extent.EndOffset);
        foreach (var property in Properties(node.GetType())) Value(json, property.Name, property.GetValue(node));
        json.WriteEndObject();
    }

    public static string File(string root, string path)
    {
        var tree = Parser.ParseFile(path, out _, out var errors);
        using var stream = new MemoryStream();
        using (var json = new Utf8JsonWriter(stream, new JsonWriterOptions { SkipValidation = true }))
        {
            json.WriteStartObject();
            json.WriteString("path", Path.GetRelativePath(root, path).Replace('\\', '/'));
            json.WriteStartArray("errors");
            // Types and modules of other files are unknown to a single file: no error of its syntax.
            foreach (var error in errors.Where(error => error.ErrorId is not ("TypeNotFound" or "ModuleNotFoundDuringParse")))
                json.WriteStringValue($"{error.Extent.StartLineNumber}: {error.ErrorId}");
            json.WriteEndArray();
            json.WritePropertyName("tree");
            Node(json, tree);
            json.WriteEndObject();
        }
        return System.Text.Encoding.UTF8.GetString(stream.ToArray());
    }
}
'@ -ReferencedAssemblies System.Text.Json, System.Collections, System.Collections.Concurrent, System.Linq, System.Runtime, System.Management.Automation, System.Memory

$out = [Console]::OpenStandardOutput()
$writer = [System.IO.StreamWriter]::new($out, [System.Text.UTF8Encoding]::new($false))
$writer.WriteLine((ConvertTo-Json -Compress @{ commands = @($commands) }))
$rootPath = (Resolve-Path -LiteralPath $Root).ProviderPath
Get-ChildItem -LiteralPath $rootPath -Recurse -File -Force |
    Where-Object { $_.Extension -in '.ps1', '.psm1', '.psd1' } | Sort-Object FullName |
    ForEach-Object { $writer.WriteLine([SyntaxWriter]::File($rootPath, $_.FullName)) }
$writer.Flush()
