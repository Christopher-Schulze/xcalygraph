import { Ax } from './d'
export function v1(a: Ax) { a.get('/u', { req: (data, headers) => { headers.has('foo') } }) } //= raxget rhhas
export function v2(a: Ax) { a.get('/u', { res: (data, headers) => { headers.has('foo') } }) }
export function v3(a: Ax) { a.get('/u', { one: (data, headers) => { headers.has('foo') } }) }
import ax from './d'
export function v4(a: Ax2) { ax.get2('/u', { m: (data, headers) => { headers.has('foo') } }) } //= rax2get rhhas
ax.get2('/user', {
  m: (data, headers) => {
    headers.has('foo'); //= rhhas
  },
});
