public virtual class Names extends ns2.Domain implements Names.HasClose {
    public interface HasClose {
        void close();
    }
    public class CodeException extends Exception {
        CodeException(Integer code) {}
    }
    public virtual class Top {
        public virtual void close() {}
        public virtual void go(String text) {}
    }
    public virtual class Mid extends Top {}
    public class Kid extends Mid implements HasClose {
        public void go(Integer count) {}
        public override void go(Id id) {}
        public void open() {}
    }
    Kid shop;
    DbService database;
    public class DbService {
        public void insert_(SObject row) {}
        public void update_(SObject row) {}
    }
    Names() {
        super(null);
    }
    public void close() {
        super.close();
        throw new CodeException('text');
    }
    void hidden(Kid kid, Top top, Handler handler, Shelf__c row) {
        Shop.state(row);
        shop.open();
        kid.close();
        top.go('text');
        handler.run();
        throw new CodeException(1);
    }
    void rows(Shelf__c row) {
        delete [SELECT s.State__c FROM Shelf__c s WHERE s.State__c = 'x'];
        insert(row);
        Database.update(row);
        List<SObject> any = [SELECT TYPEOF What__r WHEN Shelf__c THEN State__c ELSE Id END FROM Line__c];
        any = [FIND 'x' RETURNING Shelf__c(Id, State__c WHERE State__c = :ShelfState.OPEN.name()), Line__c(Id)];
        Object token = Schema.SObjectType.Line__c;
    }
}
