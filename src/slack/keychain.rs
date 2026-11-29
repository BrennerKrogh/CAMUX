use std::ptr::{self, NonNull};

use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType, kCFBooleanTrue};
use objc2_security::{
    SecItemAdd, SecItemCopyMatching, SecItemUpdate, errSecDuplicateItem, errSecItemNotFound,
    kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecReturnData,
    kSecValueData,
};

const SERVICE: &str = "dev.camux.app.slack";

fn query(
    client_id: &str,
    extra: Option<(&CFString, &CFType)>,
) -> CFRetained<CFDictionary<CFString, CFType>> {
    let service = CFString::from_static_str(SERVICE);
    let account = CFString::from_str(client_id);
    // SAFETY: These Security framework constants are valid CFStrings.
    let mut keys = unsafe { vec![kSecClass, kSecAttrService, kSecAttrAccount] };
    let mut values: Vec<&CFType> = unsafe { vec![kSecClassGenericPassword, &*service, &*account] };
    if let Some((key, value)) = extra {
        keys.push(key);
        values.push(value);
    }
    CFDictionary::from_slices(&keys, &values)
}

pub fn load(client_id: &str) -> Result<Option<Vec<u8>>, String> {
    // SAFETY: The return-data key requires a CFBoolean. The result points to
    // writable storage and on success receives a retained CFData object.
    let (status, result) = unsafe {
        let query = query(client_id, Some((kSecReturnData, kCFBooleanTrue.unwrap())));
        let mut result = ptr::null();
        (SecItemCopyMatching(query.as_opaque(), &mut result), result)
    };
    if status == errSecItemNotFound {
        return Ok(None);
    }
    check(status)?;
    let result = NonNull::new(result.cast_mut()).ok_or("The Keychain item is empty.")?;
    // SAFETY: SecItemCopyMatching handed us ownership of this object.
    let result = unsafe { CFRetained::from_raw(result) };
    let bytes = result
        .downcast_ref::<CFData>()
        .ok_or("The Keychain item is invalid.")?;
    Ok(Some(bytes.to_vec()))
}

pub fn save(client_id: &str, bytes: &[u8]) -> Result<(), String> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: The dictionaries contain Security framework keys and CF values
    // of their required types. The add call does not request a result.
    let status = unsafe {
        let item = query(client_id, Some((kSecValueData, &*data)));
        let status = SecItemAdd(item.as_opaque(), ptr::null_mut());
        if status == errSecDuplicateItem {
            let item = query(client_id, None);
            let update = CFDictionary::<CFString, CFType>::from_slices(&[kSecValueData], &[&*data]);
            SecItemUpdate(item.as_opaque(), update.as_opaque())
        } else {
            status
        }
    };
    check(status)
}

fn check(status: i32) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!(
            "Could not access Slack credentials in macOS Keychain ({status})."
        ))
    }
}
