public class CloseBatch implements Database.Batchable<SObject>, Database.Stateful {
    public Database.QueryLocator start(Database.BatchableContext context) {
        return Database.getQueryLocator([SELECT Id FROM Shelf__c]);
    }
    public void execute(Database.BatchableContext context, List<Shelf__c> scope) {
        for (Shelf__c shelf : scope) {
            Shop.state(shelf);
        }
    }
    public void finish(Database.BatchableContext context) {
    }
}
