import { Sock } from './a'
export interface Evs<T> { onOpen?(evt: string, ws: Sock): void }
export interface Upg<T = unknown, U = any, _E = Evs<T>> {
  (create: (c: string) => _E | Promise<_E>, options?: U): string
  (c: string, events: _E, options?: U): Promise<string>
}
export const c1: Upg<string> = null as any //@qc1
export const c2: Upg = null as any //@qc2
export const mk = <T>(h: (c: string) => T): Upg<T> => null as any //@qmk
export const c3: Upg<string> = mk((c) => c) //@qc3
export const c4 = mk<string>((c) => c) //@qc4
