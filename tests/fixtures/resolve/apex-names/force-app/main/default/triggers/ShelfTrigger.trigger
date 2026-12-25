trigger ShelfTrigger on Shelf__c (before insert, after update) {
    // new Repo().size();
    new ShelfHandler().run();
}
