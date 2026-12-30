import { Page, Row } from "./kinds/rows";

export class Box<in out T> {
  constructor(protected value: T) {}
  get(): T {
    return this.value;
  }
  map<U>(change: (value: T) => U): Box<U> {
    return new Box(change(this.value));
  }
  each(run: (value: T, box: Box<T>) => void | Promise<void>): this {
    return this;
  }
}

export class Shelf extends Box<Row> {
  first = box(new Page());
  read(): void {
    this.value.open();
    this.first.get().open();
  }
}

export function box<T>(value: T): Box<T> {
  return new Box(value);
}

export function pick<T>(all: T[]): T {
  return all[0];
}

export interface Maker<T> {
  new (id: number): T;
  adopt(value: T): void;
}

export interface Card {
  flip(): this;
}

export const Card: Maker<Card> = make<Card>();

export function make<T>(): Maker<T> {
  throw new Error("none");
}

export class Shop {
  build<T>(kind: Maker<T>): T {
    return new kind(1);
  }
}

export const mark = Symbol("mark");

export interface Marked {
  [mark]: Page;
}

export type Reply<T> = { ok: true; value: T } | { ok: false; reason: string };

export type Handler<T> = (value: T, host: { page: Page }) => void;

export class Source<T> {
  constructor(run: (this: Source<T>, sink: Box<T>) => void) {}
}

export function proves<T>(kind: new () => T): (value: unknown) => value is T {
  return (value): value is T => value instanceof kind;
}

export const isPage = proves(Page);
