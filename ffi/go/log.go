package kanade

// #include "kanade.h"
import "C"

import "unsafe"

// A file that exports a function must not define any in C.

//export kanadeGoLog
func kanadeGoLog(_ unsafe.Pointer, level C.kanade_log_level, message *C.char) {
	logging.RLock()
	function := logging.function
	logging.RUnlock()
	if function != nil {
		function(LogLevel(level), C.GoString(message))
	}
}
