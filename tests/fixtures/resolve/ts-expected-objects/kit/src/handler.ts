export interface Ctx { send(data: string): void } //@pcsend
export class Sock implements Ctx {
  send(data: string): void {} //@pssend
}
export interface Handler<T> {
  open(ws: T): void //@phopen
  shut(ws: T, code?: number): void //@phshut
}
export interface Events<T> {
  onMessage?: (evt: string, ws: Sock) => void
  onOpen?(evt: string, ws: Ctx): void
}
export interface Upgrade<T = unknown, U = any, _E = Events<T>> {
  (create: (c: string) => _E | Promise<_E>, options?: U): string
  (c: string, events: _E, options?: U): Promise<string>
}
export const defineUpgrade = <T>(handler: (c: string) => T): Upgrade<T> => { //@pdefine
  return ((...args: any[]) => '') as Upgrade<T>
}
export const upgrade: Upgrade<string> = defineUpgrade((c) => c) //@pupgrade
export const upgraded = defineUpgrade<string>((c) => c) //@pupgraded
export const box: Handler<Sock> = { //@pbox
  open(ws) { ws.send('a') }, //@pbopen
  shut(ws, code) { ws.send('b') } //@pbshut
}
