using System;
using System.Collections.Generic;
using System.Linq;

namespace Shop;

public class Sheet { public void Show() { } public Cell Cell { get; set; } }
public class Cell { public void Show() { } }
public record Frame(Sheet Sheet, Cell Cell);
public struct Point { public void Show() { } }

public class Views
{
    private readonly Func<Cell> _maker;
    private readonly List<Sheet> _sheets;

    public void Fallback(Sheet sheet) => (sheet ?? new Sheet()).Show();

    public void Conditional(bool wide, Cell one, Cell other)
    {
        var cell = wide ? one : other;
        cell.Show();
    }

    public void Made() => _maker().Show();

    public void Tuple()
    {
        var (sheet, cell) = (new Sheet(), new Cell());
        cell.Show();
    }

    public void Named((Sheet sheet, Cell cell) pair) => pair.cell.Show();

    public void Deconstructed(Frame frame)
    {
        var (_, cell) = frame;
        cell.Show();
    }

    public void Pattern(object value)
    {
        if (value is Frame { Sheet: var sheet }) sheet.Show();
    }

    public void Arm(object value) => _ = value switch { Frame(_, var cell) => Run(() => cell.Show()), _ => 0 };

    public void Bounded<T>(List<T> all) where T : Sheet => all[0].Show();

    public void Nullable(Point? point) => point.Value.Show();

    public void Grouped() => _sheets.GroupBy(sheet => sheet.Cell).First().First().Show();

    public void Queried() => (from sheet in _sheets where sheet != null select sheet.Cell).First().Show();

    public void Listed()
    {
        var cells = new[] { new Cell() };
        cells[0].Show();
    }

    public void Selected() => _sheets.Select(sheet => (sheet, inner: sheet.Cell)).First().inner.Show();

    public void Differing(bool wide, Sheet sheet, Cell cell)
    {
        object it = wide ? sheet : cell;
        it.Show();
    }

    public void Unknown() { var (sheet, cell) = Library.Load(); cell.Show(); }

    private int Run(Action work) => 0;
}
