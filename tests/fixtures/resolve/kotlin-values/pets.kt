package pets

class Cat(val dog: Dog) {
    fun feed() = 1
    fun next(): Cat = this
}

class Dog { fun feed() = 1 }

class Fox { fun feed() = 1 }

class Box<T>(val held: T) {
    fun get(): T = held
}

fun String.feed() = 1

fun <T> T.tap(run: (T) -> Unit): T { run(this); return this }

fun build(run: Fox.() -> Unit): Fox = Fox().apply(run)

fun makeFox() = Fox()

class Home(private val cats: List<Cat>, private val byName: Map<String, Dog>) {
    private val foxes = listOf(Fox())
    private val lazyFox by lazy { Fox() }

    fun feed() = 1

    fun listed() { cats[0].feed() }
    fun each() { cats.forEach { it.feed() } }
    fun named() { cats.filter { it.dog != null }.forEach { cat -> cat.feed() } }
    fun mapped() { cats.map { it.dog }.first().feed() }
    fun grouped() { cats.groupBy { it.dog }.values.first().last().feed() }
    fun entries() { byName.forEach { (name, dog) -> dog.feed() } }
    fun looped() { for ((name, dog) in byName) dog.feed() }
    fun kept() { foxes.first().feed() }
    fun late() { lazyFox.feed() }
    fun made() { makeFox().feed() }
    fun typed(box: Box<Dog>) { box.get().feed() }
    fun <T : Fox> bound(fox: T) { fox.feed() }
    fun tapped(dog: Dog) { dog.tap { it.feed() } }
    fun checked(pet: Any) { if (pet is Fox) { pet.feed() } }
    fun both(pet: Any) = pet is Fox && pet.feed() > 0
    fun chosen(pet: Any) { when (pet) { is Dog -> pet.feed() } }
    fun cast(pet: Any) { (pet as Cat).feed() }
    fun left(pet: Any) {
        if (pet !is Cat) return
        pet.feed()
    }

    // The receiver of the lambda, not the home.
    fun within(dog: Dog) { with(dog) { feed() } }
    fun built() { build { feed() } }
    fun inside(dog: Dog) { dog.also { feed() } }

    // Nothing says what these are, and no `String` is meant.
    fun open(pets: List<Any>) { pets.first().feed() }
    fun foreign(pet: Outside) { pet.load().feed() }
}
