@IsTest
class Handler_Tests {
    private class ShelfHandler extends Handler {
        protected override void beforeInsert() {
        }
        protected override String label() {
            return null;
        }
    }
    @IsTest
    static void runsOwnHandler() {
        Test.startTest();
        new ShelfHandler().run();
        Test.stopTest();
    }
    static testMethod void loads() {
        System.assertEquals(null, ShelfService.shelves(null));
    }
}
