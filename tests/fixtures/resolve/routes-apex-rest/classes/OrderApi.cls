@RestResource(urlMapping='/orders/*')
global class OrderApi {
    @HttpGet
    global static String show() { return ''; }

    @InvocableMethod(label='Cancel order')
    public static void cancel(List<Id> ids) {}
}
