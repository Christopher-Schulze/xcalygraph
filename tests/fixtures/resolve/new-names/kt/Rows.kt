package rows

class Row { fun run() {} }
class Fox { fun run() {} ; fun row(): Row = Row() }

class Holder(private val row: Row) {
    fun field() { row.run() }
    fun valued(fox: Fox) { val row = fox.row(); row.run() }
    fun looped(all: List<Any>) { for (row in all) { row.run() } }
    fun typed(all: List<Any>) { all.forEach { row: Fox -> row.run() } }
    fun parts(all: List<Any>) { all.forEach { (row, at) -> row.run() } }
}
