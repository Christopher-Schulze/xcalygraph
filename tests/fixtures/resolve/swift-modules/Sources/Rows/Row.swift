public struct Row {
    public init() {}
}

enum Shade {
    case plain(Int)

    static func deep(_ level: Int) -> Shade { .plain(level) }
}

struct Tone {
    static func deep(_ level: Int) -> Tone { Tone() }
}

struct Paint {
    var above: Tone?

    var shade: Shade {
        return .deep(1)
    }

    func tone() -> Tone {
        return .deep(2)
    }

    func fatalError(_ text: String, at place: Int) {}

    func stop() {
        fatalError("own", at: 1)
    }

    func end() -> Never {
        fatalError("library")
    }
}
