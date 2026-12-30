export class Row {
  kids: Row[] = []
  next(): Row {
    return this
  }
  render(): string {
    return ''
  }
}

export class Cell {
  render(): string {
    return ''
  }
}

declare function make(): Row
declare function load(): Promise<Row>
declare function all(): Promise<Row[]>

export function mapped(rows: Row[]) {
  const next = rows.map((row) => row.next())
  next[0].render()
}

export function returned(rows: Row[]) {
  rows
    .map((row) => {
      return row.next()
    })
    .forEach((row) => row.render())
}

export function flat(rows: Row[]) {
  rows.flatMap((row) => row.kids).forEach((kid) => kid.render())
}

export function constructed(rows: Row[]) {
  rows.map(() => new Cell())[0].render()
}

export function sent() {
  load().then((row) => row.render())
}

export function listed() {
  all().then((rows) => rows.forEach((row) => row.render()))
}

export async function awaited() {
  ;(await all()).forEach((row) => row.render())
}

export async function waited() {
  const [row, , other] = await Promise.all([load(), fetch('/'), load()])
  other.render()
}

export async function each(ids: string[]) {
  const rows = await Promise.all(ids.map((id) => load()))
  rows[0].render()
}

export function bound<T extends Row>(row: T) {
  row.render()
}

export class Box<T extends Row = Row> {
  constructor(private held: T) {}
  show() {
    this.held.render()
  }
}

export function computed(row: Awaited<ReturnType<typeof load>>) {
  row.render()
}

// Nothing says that these have a member of the project.
export function numbers(rows: Row[]) {
  rows.map((row) => 1).forEach((row) => row.render())
}

export function free<T>(row: T) {
  row.render()
}

export function hidden<Row>(row: Row) {
  row.render()
}

export async function foreign() {
  const [row, answer] = await Promise.all([load(), fetch('/')])
  answer.render()
}
