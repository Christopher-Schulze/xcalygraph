program App;

uses Horse;

procedure Show(Req: THorseRequest; Res: THorseResponse);
begin
end;

begin
  { THorse.Get('/old', Show); }
  (* THorse.Get('/older', Show); *)
  THorse.Get('/new', Show);
end.
