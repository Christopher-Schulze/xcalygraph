export class Sock { ping(): void {} //@rsping
}
export class Other { ping(): void {} //@roping
}
interface E1 { onOpen(evt: string, ws: Sock): void }
interface E2 { onOpen?(evt: string, ws: Sock): void }
interface E3<T> { onOpen(evt: string, ws: Sock): void }
declare const u1: { (e: (c: string) => E1): string }
interface U2 { (e: (c: string) => E2): string }
declare const u2: U2 //@ru2
interface U3<T = unknown, _E = E1> { (e: (c: string) => _E): string }
declare const u3: U3 //@ru3
interface U4<T = unknown, _E = E3<T>> { (e: (c: string) => _E): string }
declare const u4: U4 //@ru4
interface U5<_E = E1> {
  (e: (c: string) => _E, o?: string): string
  (c: string, o: _E): Promise<string>
}
declare const u5: U5 //@ru5
declare const u6: U3<string> //@ru6
export function a2() { u2((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= ru2 rsping
export function a3() { u3((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= ru3 rsping
export function a4() { u4((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= ru4 rsping
export function a5() { u5((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= ru5 rsping
export function a6() { u6((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= ru6 rsping
