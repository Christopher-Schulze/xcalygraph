public class ShelfHandler extends Handler {
    protected override void beforeInsert() {
        ShelfService.add();
    }
    protected override String label() {
        return Label.Shelf;
    }
}
