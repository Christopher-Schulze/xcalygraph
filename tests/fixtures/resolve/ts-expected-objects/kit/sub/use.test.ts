import shop, { ShopError } from 'shopkit';
export async function s1() { await shop.get('a'); } //= psget
export async function s2() { const e = await shop
  .post('a'); } //= pspost
export function s3() { return typeof ShopError; }
export function s4() { return shop.create().get('b'); } //= pcreate psget
