struct Row { func good() {} }
struct Page { func good() {}; func bad() {} }

struct Parser {
    func parse(arguments: [String]) throws -> Row { Row() }
    func parse(arguments: [String]) async throws -> Page { Page() }
    func all() -> Row { Row() }
    func all(in range: Range<Int>) -> Page { Page() }
    func seen(_ size: Int = 0, deep: Bool = false) -> Row { Row() }
}

extension Parser {
    @_disfavoredOverload
    func seen(_ size: Int = 1) -> Page { Page() }
}

func plain(parser: Parser) throws { try parser.parse(arguments: []).good() }

func waiting(parser: Parser) async throws { try await parser.parse(arguments: []).bad() }

func bound(parser: Parser) async throws {
    async let row = parser.parse(arguments: [])
    try await row.bad()
}

func empty(parser: Parser) { parser.all().good() }

func favored(parser: Parser) { parser.seen(1).good() }
