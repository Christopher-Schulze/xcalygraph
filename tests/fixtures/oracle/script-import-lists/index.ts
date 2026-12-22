import {
  Target,
  make,
} from "./definitions";
export { Target as Renamed } from "./definitions";

export function caller(): Target {
  return make();
}
