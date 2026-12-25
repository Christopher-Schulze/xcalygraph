import ArgumentParser

@main
struct Shop: ParsableCommand {
    static let configuration = CommandConfiguration(subcommands: [CancelTask.self])
}

struct CancelTask: ParsableCommand {
    @Flag var force = false
    func run() throws { cancel() }
}

struct Ghost: ParsableCommand {
    func run() throws {}
}

func cancel() {}
