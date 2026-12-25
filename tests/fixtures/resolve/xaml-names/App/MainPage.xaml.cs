namespace Demo;
public partial class MainPage
{
    public MainPage() { InitializeComponent(); DataContext = new MainModel(); Heading.Text = ""; }
    object DataContext { get; set; }
    void OnSave(object sender, object e) { }
    void OnCell(object sender, object e) { }
    void OnGone(object sender, object e) { }
}
