export class AuthMiddleware { use(req: unknown, res: unknown, next: () => void) { next() } }
export class RolesGuard { canActivate() { return true } }
