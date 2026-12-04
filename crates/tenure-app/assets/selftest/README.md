# Built-in test heap

`heap.phd.gz` contains the OpenJ9 PHD produced by **Capture.java** running in an isolated test JVM (OpenJ9 Java 21 on macOS/AArch64). The program takes no input, starts one waiting thread, shares a five-byte array between two nodes, and requests an array too large for its heap. The PHD contains the resulting class and object graph. The self-test constructs its small companion text in Rust.

The SHA-256 of the uncompressed PHD is `ba180f829b4312b2b1183e7db982122e341cd5cae5059bbd3f45bb83aaeac9c2`. Object addresses depend on the JVM run. The bundled file keeps the companion's test addresses stable.
