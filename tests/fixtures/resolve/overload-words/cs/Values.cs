using System.Collections.Generic;
using System.IO;

namespace Shop.Tests;

public interface ISink { }

public class Stamp
{
    public DateTimeOffset At { get; }
    public Trace? Trace { get; }
}

public class Values
{
    static Row Render(object value, IFormatProvider format = null) { return null; }
    static Page Render(object value, TextWriter writer, IFormatProvider format = null) { return null; }

    static Row Pad(TextWriter writer, string text) { return null; }
    static Page Pad(TextWriter writer, Sink text) { return null; }

    static Page Write(string text, params object[] values) { return null; }
    static Row Write(string text, ReadOnlySpan<object> values) { return null; }

    static Row Fill(IEnumerable<ISink> sinks) { return null; }
    static Page Fill(ISink sink) { return null; }
    static Page Fill(Type sink) { return null; }

    static Page Show(object value, TextWriter writer) { return null; }
    static Row Show<T>(T value, TextWriter writer) where T : struct, IFormattable { return null; }

    void Otherwise(IFormatProvider format) { Render(1, format ?? Library.Current).Good(); }

    void Writer()
    {
        var buffer = new StringWriter();
        Render(1, buffer).Bad();
    }

    void Text(TextWriter writer, Stamp stamp) { Pad(writer, stamp.Trace?.ToString() ?? "").Good(); }

    void Span(string text, ReadOnlySpan<object> values) { Write(text, values).Good(); }

    void Items(ISink sink) { Fill([sink]).Good(); }

    void Date(Stamp stamp, TextWriter writer) { Show(stamp.At, writer).Good(); }

    void Unknown(TextWriter writer) { Render(1, Library.Current).Good(); }
}
