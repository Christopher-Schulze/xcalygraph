public class Fits {
    void one(Object value) {}
    void one(SObject row) {}
    void rows(Shelf__c row) {}
    void rows(List<SObject> rows) {}
    void open(ns2.Handler handler) {}
    void open(Object value) {}
    void page(PageReference page) {}
    void page(Object value) {}
    void kind(DisplayType kind) {}
    void kind(SObjectField field) {}
    void amount(Double value) {}
    void amount(Object value) {}
    void count(Integer value) {}
    void count(Decimal value) {}
    void count(Boolean value) {}
    void text(String value) {}
    void text(Integer value) {}
    void each(Iterable<String> values) {}
    void each(List<String> values) {}
    void groups(List<Shelf__c> rows) {}
    void groups(List<AggregateResult> rows) {}
    void run(Boolean flag, HttpResponse response, Line__c line, Integer x, String s) {
        one(response);
        rows([SELECT Id FROM Shelf__c]);
        open(new ns2.Outside());
        page(Page.Shelves);
        kind(Schema.DisplayType.STRING);
        amount(line.Count__c);
        count(flag ? 1 : 2.5);
        count(x >> 2);
        text(s.charAt(0));
        each(new List<String>());
        groups([SELECT COUNT(Id) c FROM Shelf__c GROUP BY State__c]);
        count(flag ? missing() : 1);
        s.replace('a', '').replace('a', '').replace('a', '').replace('a', '').replace('a', '')
            .replace('a', '').replace('a', '').replace('a', '').replace('a', '').replace('a', '')
            .replace('a', '').replace('a', '').replace('a', '').replace('a', '').replace('a', '')
            .replace('a', '').replace('a', '').replace('a', '').replace('a', '').replace('a', '')
            .replace('a', '').replace('a', '').replace('a', '').replace('a', '').replace('a', '');
    }
}
