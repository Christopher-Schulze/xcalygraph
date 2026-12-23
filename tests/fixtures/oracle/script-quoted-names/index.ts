import { Store } from "./definitions";

export function caller(store: Store): void {
  store["~run"]();
}
