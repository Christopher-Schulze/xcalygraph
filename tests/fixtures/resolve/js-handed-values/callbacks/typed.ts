export function done(x: number): void {}
export function other(x: number): void {}
export function run(cb: (x: number) => void, opts: { onDone: (x: number) => void }): void {
  cb(1);
}
export class Shop {
  constructor(private handler: (x: number) => void) {}
  go(): void {
    run(this.after, { onDone: other });
  }
  after(): void {}
}
run(done, { onDone: other });
export const each = (list: number[], fn: (x: number) => void) => list.map((x) => fn(x));
each([], other);
