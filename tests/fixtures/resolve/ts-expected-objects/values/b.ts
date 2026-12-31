export class Node { toString(): string { return '' } //@rnstr
  toText(): string { return '' } //@rntext
}
export class Frag extends Node { constructor(readonly a: string, b: any, kids: any) { super() } //@rfrag
}
export function c1(p: any) { return (Array.isArray(p.a) ? new Frag('', {}, p.a) : p.a).toString() }
export function c2(p: any) { return (Array.isArray(p.a)
  ? new Frag('', {}, p.a)
  : p.a
).toText() } //= rntext
export function c3(p: any) { return p ? (Array.isArray(p.a) ? new Frag('', {}, p.a) : p.a).toText() : '' }
export function c4(p: any) {
  let r
  try {
    r = typeof p.a === 'string' ? '' : p.b ? (Array.isArray(p.a)
      ? new Frag('', {}, p.a)
      : p.a
    ).toString() : 'x'
  } catch (e) { }
  return r
}
export async function c5(n: Node) { return String(await n.toString()) }
export interface Router<T> { match(a: string): T } //@rrmatch
export function c6<T>(this: Router<T>, a: string) {
  const match = ((b) => { return b as any }) as Router<T>['match']
  this.match = match
  return match(a)
}
export function c7(r: Router<string>, a: string) {
  const find: Router<string>['match'] = r.match
  return find(a)
}
interface Set<E> { (key: string, value: E): void } //@rset
export class Holder { set: Set<string>; go(s: Set<number>) {} }
