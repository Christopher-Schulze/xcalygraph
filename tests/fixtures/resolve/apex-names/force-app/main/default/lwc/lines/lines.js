import { LightningElement } from 'lwc';
import STATE from '@salesforce/schema/Shelf__c.State__c';
import Shelf from 'c/shelf';
export default class Lines extends LightningElement {
    state = STATE;
    open() {
        return new Shelf();
    }
}
