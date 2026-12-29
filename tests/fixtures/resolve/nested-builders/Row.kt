package kotlinshop

class KRow {
    class KBuilder {
        fun size(count: Int): KBuilder = this
        fun build(): KRow = KRow()
    }
}

class KCell {
    class KBuilder {
        fun size(count: Int): KBuilder = this
        fun build(): KCell = KCell()
    }
}

fun rowOf() = KRow.KBuilder().size(1).build()

fun cellOf() = KCell.KBuilder().build()
