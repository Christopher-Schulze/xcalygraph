program Shop;

uses Horse;

procedure ShowOrder(Req: THorseRequest; Res: THorseResponse; Next: TProc);
begin
  Res.Send('');
end;

begin
  THorse.Group.Prefix('/api').Get('/orders/:id', ShowOrder);
  THorse.Listen(80);
end.
