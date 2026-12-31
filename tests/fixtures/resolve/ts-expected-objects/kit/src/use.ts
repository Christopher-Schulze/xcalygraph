import { box, upgrade, upgraded, Sock } from './handler'
export function u1(s: Sock) { box.open(s) }
export function u2(s: Sock) { box.shut(s) }
export function u3() {
  upgrade((c) => ({ //= pupgrade
    onMessage(event, ws) { ws.send('x') } //= pssend
  }))
}
export function u4() {
  return upgraded(() => ({ //= pupgraded
    onMessage: (event, ws) => {
      ws.send('y') //= pssend
    },
    onOpen(event, ws) {
      ws.send('z') //= pcsend pssend
    }
  }))
}
export class Frag { constructor(readonly a: string, kids: any) {}
  toText(): string { return '' } //@pftext
}
export function u5(a: any) {
  return (Array.isArray(a) ? new Frag('', a) : a).toText()
}
export interface Router<T> { match(a: string): T } //@prmatch
export function u6<T>(this: Router<T>, a: string) {
  const match = ((b) => { return b as any }) as Router<T>['match']
  return match(a)
}
interface Set<E> { (key: string, value: E): void } //@pset
interface Map2 { set: Set<string>; go: Set<number> }
