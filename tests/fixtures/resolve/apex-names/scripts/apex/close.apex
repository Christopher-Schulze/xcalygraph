List<Shelf__c> shelves = [SELECT Id FROM Shelf__c];
for (Shelf__c shelf : shelves) {
    Shop.state(shelf);
}
insert shelves;
System.enqueueJob(new CloseJob());
