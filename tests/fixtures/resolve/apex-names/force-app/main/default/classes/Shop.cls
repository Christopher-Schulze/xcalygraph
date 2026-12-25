public class Shop extends Repo {
    public class Row extends Repo.Row {
    }
    public Shop() {
        super(1);
    }
    public override List<Shelf__c> load(Id shelfId) {
        Row row = new Row();
        List<Row> rows = new List<Row>{ row };
        rows.size();
        rows[0].compareTo(null);
        return super.load(shelfId);
    }
    public void decoy() {
    }
    public static ShelfState state(Shelf__c shelf) {
        switch on ShelfState.valueOf(shelf.State__c) {
            when OPEN {
                return shelfstate.closed;
            }
            when else {
                return ShelfState.OPEN;
            }
        }
    }
}
