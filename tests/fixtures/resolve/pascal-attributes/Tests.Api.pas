unit Tests.Api;

interface

type
  [TestFixture]
  TApiTest = class(TObject)
  public
    procedure Stop;
    [Test]
    [TestCase('One', '1')]
    procedure TestGet;
  end;

  [Weak]
  TOther = class(TObject)
  public
    procedure Stop;
  end;

implementation

procedure Handle(Req: TObject);
begin
end;

procedure TApiTest.TestGet;
begin
  Register('/x', [Handle]);
  Stop;
end;

procedure TApiTest.Stop;
begin
end;

procedure TOther.Stop;
begin
end;

end.
