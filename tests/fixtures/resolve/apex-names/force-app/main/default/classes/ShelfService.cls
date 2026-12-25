public with sharing class ShelfService {
    @AuraEnabled(cacheable=true)
    public static List<Shelf__c> shelves(Id shelfId) {
        Repo repo = new Shop();
        List<Shelf__c> found = REPO.LOAD(shelfId);
        repo.load(found);
        repo.next?.shop.decoy();
        ((Shop) repo).decoy();
        return found;
    }
    @InvocableMethod(label='Close shelves')
    public static void close(List<Id> ids) {
        System.enqueueJob(new CloseJob());
        Database.executeBatch(new CloseBatch(), Repo.PAGE);
        String text = 'delete ids; Shop.state(null)';
        List<SObject> any = Database.query('SELECT Id FROM Shelf__c');
    }
    public static void add() {
        Shelf__c shelf = new Shelf__c(State__c = 'OPEN');
        insert shelf;
    }
    public static void drop(Shelf__c shelf) {
        delete shelf;
    }
}
