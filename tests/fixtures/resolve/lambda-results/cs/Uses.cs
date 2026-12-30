using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading.Tasks;

namespace Shop;

public class Page
{
    public void Open() { }
    public void PageOnly() { }
}

public class Row
{
    public Page Page { get; }
    public List<Page> Pages { get; }
    public string Name { get; }
    public void Open() { }
    public void RowOnly() { }
    public Task<Page> LoadAsync() { return null; }
    public R Map<R>(Func<Row, R> change) { return change(this); }
}

public class Store
{
    public Task<Row> FindAsync(int id) { return null; }
    public Task<List<Row>> AllAsync() { return null; }
}

public class Shelf
{
    public List<Page> Rows { get; }
}

public class Uses
{
    private readonly List<Row> _rows;
    private readonly Store _store;
    private readonly List<Row> Rows;

    void Select() { _rows.Select(row => row.Page).First().PageOnly(); }

    void TwoSelects()
    {
        var page = _rows.Select(row => row.Map(it => it)).Select(row => row.Page).First();
        page.PageOnly();
    }

    void SelectMany() { foreach (var page in _rows.SelectMany(row => row.Pages)) page.PageOnly(); }

    void Group() { foreach (var group in _rows.GroupBy(row => row.Name)) foreach (var row in group) row.RowOnly(); }

    void Named() { _rows.ToDictionary(row => row.Name, row => row.Page)["a"].PageOnly(); }

    void Own(Row row) { row.Map(it => it.Page).PageOnly(); }

    async Task Awaits()
    {
        var row = await _store.FindAsync(1);
        row.RowOnly();
    }

    async Task AwaitsList() { foreach (var row in await _store.AllAsync()) row.RowOnly(); }

    async Task AwaitsHere() { (await _store.FindAsync(1)).RowOnly(); }

    async Task Runs()
    {
        var page = await Task.Run(() => new Page());
        page.PageOnly();
    }

    void Made()
    {
        var rows = new List<Row>();
        rows[0].RowOnly();
    }

    void Out(Dictionary<int, Row> rows)
    {
        if (rows.TryGetValue(1, out var row)) row.RowOnly();
    }

    void Query() { var names = from row in _rows where row.Page != null select row.Map(it => it.Name); }

    void OtherRows(Shelf shelf) { foreach (var row in shelf.Rows) row.PageOnly(); }

    void Unknown() { _rows.Select(row => row.Name + row.Page).First().Open(); }

    void Changed() { _rows.Select(row => Library.Convert(row)).First().Open(); }
}
