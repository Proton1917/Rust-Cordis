// DOC-15 §7、ADR-0039：绑定以显式 Transport 管理调用与资源引用。
import { Tagged, Some, bindRuntime, type Option, type ResultValue, type Transport, type Schema } from "cordis-sdk";
export { Tagged, Some, type Option, type ResultValue, type Transport };

export const SCHEMA: Schema = {"package":"cordis:typescript-resources@1.0.0","services":[{"class":"Resources","interface":"resources@1.0","methods":[{"async":false,"error":null,"name":"make","params":[{"name":"value","type":{"kind":"string"}}],"python":"make","result":{"ref":"1"},"since":null,"typescript":"make"},{"async":true,"error":null,"name":"borrow_value","params":[{"name":"value","type":{"ref":"3"}}],"python":"borrow_value","result":{"kind":"string"},"since":null,"typescript":"borrowValue"},{"async":false,"error":null,"name":"mirror","params":[{"name":"value","type":{"ref":"1"}}],"python":"mirror","result":{"ref":"1"},"since":null,"typescript":"mirror"}]},{"class":"Item","interface":"resources.item@1.0","methods":[{"async":false,"error":null,"name":"read","params":[],"python":"read","result":{"kind":"string"},"since":null,"typescript":"read"},{"async":true,"error":null,"name":"wait","params":[],"python":"wait","result":{"kind":"string"},"since":null,"typescript":"wait"},{"async":false,"error":null,"name":"echo","params":[{"name":"value","type":{"ref":"1"}}],"python":"echo","result":{"ref":"1"},"since":null,"typescript":"echo"}]}],"types":{"0":{"borrowed":false,"class":"Item","kind":"resource","service":"resources.item@1.0"},"1":{"borrowed":false,"class":"Item","kind":"resource","service":"resources.item@1.0"},"2":{"class":"Offered","fields":[{"name":"item","python":"item","type":{"ref":"1"},"typescript":"item"}],"kind":"record"},"3":{"borrowed":true,"class":"Item","kind":"resource","service":"resources.item@1.0"}}};

export interface Resources {
    make(value: string): Item;
    borrowValue(value: Item): Promise<string>;
    mirror(value: Item): Item;
}
export class ResourcesClient {
    private readonly transport: Transport;
    constructor(transport: Transport) {
        this.transport = transport;
    }
    async make(value: string): Promise<Item> {
        return await invoke(this.transport, "resources@1.0", 0, [value]) as Item;
    }
    async borrowValue(value: Item): Promise<string> {
        return await invoke(this.transport, "resources@1.0", 1, [value]) as string;
    }
    async mirror(value: Item): Promise<Item> {
        return await invoke(this.transport, "resources@1.0", 2, [value]) as Item;
    }
}

export interface Item {
    read(): string;
    wait(): Promise<string>;
    echo(value: Item): Item;
}
export class ItemClient {
    private readonly transport: Transport;
    constructor(transport: Transport) {
        this.transport = transport;
    }
    async read(): Promise<string> {
        return await invoke(this.transport, "resources.item@1.0", 0, []) as string;
    }
    async wait(): Promise<string> {
        return await invoke(this.transport, "resources.item@1.0", 1, []) as string;
    }
    async echo(value: Item): Promise<Item> {
        return await invoke(this.transport, "resources.item@1.0", 2, [value]) as Item;
    }
}

export interface Offered {
    item: Item;
}


const CLIENTS: Record<string, new (transport: Transport) => unknown> = {Resources: ResourcesClient, Item: ItemClient};
const _runtime = bindRuntime(SCHEMA, CLIENTS);
export const { encodeValue, decodeValue, dispatch } = _runtime;
const { invoke } = _runtime;
