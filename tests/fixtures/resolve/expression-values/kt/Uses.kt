package shop

open class Shelf(val book: Book?) {
    fun lift() {}
    fun move() {}
    operator fun plus(other: Shelf): Book = Book()
    operator fun get(at: Int): Book = Book()
}

class Book {
    fun lift() {}
}

open class Case : Shelf(null)

fun move() {}

class Views(private val shelves: List<Shelf>) {
    fun chosen(wide: Boolean, one: Shelf) {
        val shelf = if (wide) one else Shelf(null)
        shelf.lift()
    }

    fun fallback(shelf: Shelf) = (shelf.book ?: Book()).lift()

    fun arms(kind: Int) {
        val book = when (kind) { 1 -> Book(); else -> Book() }
        book.lift()
    }

    fun pair() {
        val (shelf, book) = Pair(Shelf(null), Book())
        book.lift()
    }

    fun added(shelf: Shelf) = (shelf + shelf).lift()

    fun indexed(shelf: Shelf) = shelf[1].lift()

    fun parted() = shelves.partition { it.book == null }.first[0].lift()

    fun received(shelf: Shelf) = with(shelf) { book?.lift() }

    fun anonymous() = object : Shelf(null) { fun run() = move() }

    fun again() {
        var shelf: Shelf = Case()
        shelf = Shelf(null)
        shelf.lift()
    }

    fun <T> bounded(shelf: T) where T : Shelf = shelf.lift()

    fun unknown(wide: Boolean) {
        val shelf = if (wide) load() else null
        shelf.lift()
    }
}
