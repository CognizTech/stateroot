import { parentPort } from "worker_threads";
import { StoreReader, type ReadRequest } from "./storeReader";

const reader = new StoreReader();
parentPort!.on("message", (request: ReadRequest) => {
  parentPort!.postMessage(reader.refresh(request));
});
