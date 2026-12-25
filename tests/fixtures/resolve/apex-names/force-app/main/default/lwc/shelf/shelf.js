import { LightningElement } from 'lwc';
import shelves from '@salesforce/apex/ShelfService.shelves';
export default class Shelf extends LightningElement {
    async connectedCallback() {
        this.rows = await shelves({ shelfId: null });
    }
}
