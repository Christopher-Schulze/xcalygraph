export class Heads { has(a: string): boolean { return true } } //@rhhas
export class Decoy { has(a: string): boolean { return true } }
export interface Raw { [key: string]: string }
type Named = { Server: string }
export type RawHeads = Partial<Raw & Named>;
export type ResHeads = RawHeads | (Partial<RawHeads> & Heads);
export interface ReqT { (this: Conf, data: any, headers: Heads): any }
export interface ResT { (this: Conf, data: any, headers: ResHeads, status?: number): any }
export interface Conf { req?: ReqT | ReqT[]; res?: ResT | ResT[]; one?: ResT }
export declare class Ax { 
  get<T = any>(url: string, conf?: Conf): Promise<T> //@raxget
}
export type And = RawHeads & Heads;
export interface Multi {
  (
    this: Conf,
    data: any,
    headers: And,
    status?: number
  ): any;
}
export interface Conf2 { m?: Multi | Multi[] }
export declare class Ax2 {
  get2<T = any, R = Heads, D = any>(url: string, conf?: Conf2): Promise<R>; //@rax2get
}
export interface Ax3 extends Ax2 { (c: Conf2): string } //@rax3
declare const ax: Ax3;
export default ax;
