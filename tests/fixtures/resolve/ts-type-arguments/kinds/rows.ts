export class Row {
  next?: Row;
  open(): void {}
  page(): Page {
    return new Page();
  }
}

export class Page {
  open(): void {}
}

export function load(): Row {
  return new Row();
}
