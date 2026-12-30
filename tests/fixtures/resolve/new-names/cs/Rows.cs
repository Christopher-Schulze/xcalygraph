namespace Rows;

class Row { public void Run() {} }
class Fox { public void Run() {} }

class Holder
{
    private Row row;

    void Field() { row.Run(); }
    void Unknown() { Load(out var row); row.Run(); }
    void Typed() { Load(out Fox row); row.Run(); }
    void Pattern(object o) { if (o is Fox { } row) row.Run(); }
    void Query(object[] all) { var q = from row in all select row.Run(); }
}
