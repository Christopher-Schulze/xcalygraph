export interface Ctx { send(data: string): void } //@qcsend
export class Sock { send(data: string): void {} //@qssend
  ping(): void {} //@qsping
}
export class Other { ping(): void {} //@qoping
}
interface Ev { onMessage?: (evt: string, ws: Sock) => void; onOpen(evt: string, ws: Sock): void }
declare function f0(e: Ev): void //@qf0
declare function f1(e: () => Ev): void //@qf1
declare function f2(e: () => Ev | Promise<Ev>): void //@qf2
declare function f3<T>(n: number, e: { run(a: Sock): void }): void //@qf3
interface Up { (e: (c: string) => Ev): string }
declare const up: Up //@qup
interface Up2<_E = Ev> { (e: (c: string) => _E | Promise<_E>): string; (c: string, e: _E): number }
declare const up2: Up2 //@qup2
class Srv { serve(e: Ev) {} //@qserve
  constructor(e: Ev) {}
}
export function a0() { f0({ onMessage(e, ws) { ws.ping() } }) } //= qf0 qsping
export function a1() { f0({ onMessage: (e, ws) => ws.ping() }) } //= qf0 qsping
export function a2() { f0({ onOpen: (e, ws) => ws.ping() }) } //= qf0 qsping
export function a3() { f1(() => ({ onOpen(e, ws) { ws.ping() } })) } //= qf1 qsping
export function a4() { f2(() => ({ onOpen(e, ws) { ws.ping() } })) } //= qf2 qsping
export function a5() { up((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= qup qsping
export function a6() { up2((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= qup2 qsping
export function a7(s: Srv) { s.serve({ onOpen(e, ws) { ws.ping() } }) } //= qserve qsping
export function a8() { new Srv({ onOpen(e, ws) { ws.ping() } }) }
export function a9() { f3(1, { run(ws) { ws.ping() } }) } //= qf3 qsping
export function b0() { const ev: Ev = { onOpen(e, ws) { ws.ping() } }; return ev } //= qsping
export function b1() { up2('a', { onOpen(e, ws) { ws.ping() } }) } //= qup2 qsping
