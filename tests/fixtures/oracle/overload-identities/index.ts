export class Request {
  header(name: string): string
  header(): string[]
  header(name?: string): string | string[] {
    return name ? 'one' : ['all']
  }
}
export class Context {
  header(): void {}
}
export function read(request: Request): void {
  request.header('a')
}
