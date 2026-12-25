export async function loadProduct(id: number) {
  return fetch(`/products/${id}`)
}

export async function addProduct(id: number) {
  return fetch('/cart', { method: 'POST', body: String(id) })
}

export function image() {
  return fetch('/products/logo.png')
}
