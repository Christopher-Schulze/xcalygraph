import { Box, Card, Handler, Marked, Reply, Shelf, Shop, Source, box, isPage, mark, pick } from "./boxes";
import { Page, Row } from "./kinds/rows";
import * as kinds from "./kinds";

export function declared(rows: Box<Row>) {
  rows.get().open();
}

export function changed(rows: Box<Row>) {
  rows.map((row) => row.page()).get().open();
}

export function inherited(shelf: Shelf) {
  shelf.get().open();
}

export function inferred() {
  const pages = box(new Page());
  pages.get().open();
  pick([new Row()]).open();
}

export function visited(rows: Box<Row>) {
  rows.each((row) => row.open());
}

export function constructed() {
  new Card(1).flip();
  Card.adopt(new Card(2));
}

export function built(shop: Shop) {
  shop.build(Card).flip();
}

export function marked(value: Marked) {
  value[mark].open();
}

export function answered(reply: Reply<Page>) {
  if (reply.ok) reply.value.open();
}

export const handle: Handler<Row> = (row, { page }) => {
  row.open();
  page.open();
};

export function proven(value: unknown) {
  if (isPage(value)) value.open();
}

export function sourced() {
  return new Source<Page>((sink) => sink.get().open());
}

export function nested() {
  kinds.pages.load().open();
  const row = new kinds.rows.Row();
  row.open();
}

const all = { ...kinds.rows, extra: () => new Page() };

export function spread() {
  all.load().open();
}

export function local(rows: Row[]) {
  const last = () => {
    const row = rows[rows.length - 1];
    return row;
  };
  last().open();
  rows.forEach(({ next }) => next?.open());
}

export function own() {
  const timer = box(() => timer.get());
}

export function standard(value: unknown) {
  (value as string).open();
  Object.build(value);
  const names: string[] = [];
  names.load();
}

export function indexed(row: Row["next"]) {
  row?.open();
}

export function members(row: Marked["open"]) {
  row.open();
}
