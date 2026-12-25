/** Größe – überall: new Shop().decoy(); */
public virtual with sharing class Repo {
    public static final Integer PAGE = 50;
    public Shop shop { get; private set; }
    public Repo next;
    public Repo() {
        this(PAGE);
    }
    public Repo(Integer size) {
        this.shop = new Shop();
    }
    public virtual List<Shelf__c> load(Id shelfId) {
        return [SELECT Id, State__c FROM Shelf__c WHERE Id = :shelfId AND State__c != 'new Shop().decoy()'];
    }
    public virtual List<Shelf__c> load(List<Shelf__c> shelves) {
        return shelves;
    }
    public Integer size() {
        return PAGE;
    }
    public virtual class Row implements Comparable {
        public Integer compareTo(Object other) {
            return size((Row) other);
        }
        private Integer size(Row row) {
            return 1;
        }
    }
}
