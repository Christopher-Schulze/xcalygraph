package store

import java.io.OutputStream
import other.Allocator

interface Sink {
    fun write(row: Row, count: Int)
    fun flush()
}

class Segment {
    fun split(count: Int): Segment = this
}

class Row {
    var head: Segment? = null
    val size = 1
    fun first(): Segment? = head
}

open class Base {
    fun close() {}
}

class Writer(val sink: Sink) : Base() {
    val row = Row()

    fun close(hard: Boolean) {}

    fun send() {
        commonSend()
    }
}

class Unrelated {
    fun close() {}

    fun Writer.finish() {
        close()
        sink.flush()
    }
}

internal fun Writer.commonSend() {
    sink.write(row, row.size)
    this.sink.flush()
    close()
    row.head = row.head!!.split(2)
}

fun nullable(source: Row, spare: Segment?) {
    source.head?.split(4)
    source.first()?.split(5)
    spare?.split(6)
}

internal fun Allocator.write(bytes: ByteArray, offset: Int = 0) {}

internal fun Allocator.write(text: String) {}

internal fun Segment.join() {}

fun foreign(out: OutputStream, data: ByteArray, thread: Thread) {
    out.write(data, 1)
    thread.join()
}

fun unseen(data: ByteArray, allocator: Allocator) {
    load().write(data)
    allocator.write(data)
}

interface Inspector {
    fun data(container: Row, name: String, outer: String?): Row
}

fun Inspector.data(name: String, outer: String?): Row = data(Row(), name, outer)

fun inspect(inspector: Inspector?) {
    inspector?.data("a", null)
}

fun inspectWhole(inspector: Inspector, row: Row) {
    inspector.data(row, "a", null)
}

class RowInspector : Inspector {
    override fun data(container: Row, name: String, outer: String?): Row = container
}

interface Tagged {
    fun tag(type: String): Row?
}

fun <T : Any> Tagged.tag(): Row? = tag("row")

fun Tagged.rowTag(): Row? = tag<Row>()
