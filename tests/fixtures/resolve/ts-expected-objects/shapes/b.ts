import { c1, c2, c3, c4 } from './h'
export function a1() { c1((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= qc1 qsping
export function a2() { c2((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= qc2 qsping
export function a3() { c3((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= qc3 qsping
export function a4() { c4((c) => ({ onOpen(e, ws) { ws.ping() } })) } //= qc4 qsping
export function a5() { return c1(() => ({ onOpen: (e, ws) => {
  ws.ping() //= qsping
} })) } //= qc1
