namespace Desk;
public partial class Panel { }
public partial class PanelModel
{
    [ObservableProperty] private string _query = "";
    [RelayCommand] private void Run() { }
    public Hit[] Hits { get; } = [];
}
public class Hit { public string Caption { get; set; } = ""; }
