export class Shop {
  get(url: string): Promise<string>; //@psget
  post(url: string): Promise<string>; //@pspost
}
export class ShopError extends Error { //@pserror
}
export interface ShopStatic extends Shop { create(): Shop; } //@pcreate
declare const shop: ShopStatic;
export default shop;
