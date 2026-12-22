import { Store } from "./definitions";

export function caller(): void {
  const first = new Store();
  first.run();
}
