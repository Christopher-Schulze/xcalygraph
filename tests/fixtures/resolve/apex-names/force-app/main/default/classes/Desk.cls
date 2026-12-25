public class Desk extends ShelfHandler implements Desk.AfterDelete {
    public interface AfterDelete {
        void afterDelete(List<SObject> rows);
    }
    public class DeskException extends Exception {}
    private static String name = Desk.DeskException.class.getName();
    private Integer total { get { return total ?? count(null, 1); } set; }

    public Desk() {
        super();
    }
    public void afterDelete(List<SObject> rows) {
        ((AfterDelete) rows[0]).afterDelete(rows);
        log(new DeskException('text'));
        log(new DmlException('text'));
        log(TriggerOperation.AFTER_DELETE.name());
        log(Shelf__c.State__c);
        log(Line__c.SObjectType);
    }
    void log(Exception error) {}
    void log(String text) {}
    void log(SObjectField field) {}
    void log(SObjectType kind) {}
    static Integer count(Shelf__c shelf, Integer start) {
        for (Line__c line : shelf.Lines__r) {
            start += line.Count__c.intValue();
            show(line.Count__c, line.Shelf__r.State__c);
        }
        List<Shelf__c> found = [
            SELECT Id, (SELECT Count__c FROM Lines__r)
            FROM Shelf__c
            WHERE Id IN (SELECT Shelf__c FROM Line__c WHERE Shelf__r.State__c = :ShelfState.OPEN.name())
        ];
        EventBus.publish(new Shelf__e());
        new DataWeaveScriptResource.shelves().execute(null);
        return start;
    }
    static void show(Decimal amount, Object any) {}
    static void show(Id shelf, Object any) {}
    static void unsure(Account row) {
        row.load();
        missing.load(row);
        log(row.Any__c);
    }
}
