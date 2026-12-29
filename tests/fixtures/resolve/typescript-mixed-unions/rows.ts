export class Row {
  render(): string {
    return ''
  }
}

export class Cell {
  render(): string {
    return ''
  }
}

type Child = string | Promise<string> | Row | Child[] | null

export function byAlias(child: Child) {
  child.render()
}

export function byParameter(child: string | Row) {
  if (typeof child !== 'string') return child.render()
}

export class Box {
  held: number | Row = 0

  show() {
    this.held.render()
  }
}

export function ofLists(child: number | Row[]) {
  child.render()
}

export function ofTexts(child: string | number) {
  child.render()
}

export function ofBoth(child: Row | Cell) {
  child.render()
}
