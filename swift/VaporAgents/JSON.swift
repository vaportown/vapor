// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation

typealias Object = [String: Any]

extension Object {
    func hasOnly(_ keys: String...) -> Bool {
        self.keys.allSatisfy(keys.contains)
    }
}

enum AgentJSON {
    /// Foundation accepts repeated names and can keep a different value from
    /// the app's decoder. Reject them before either side interprets a tool call.
    static func object(_ data: Data) throws -> Object {
        guard data.count <= 131_072, String(data: data, encoding: .utf8) != nil else {
            throw AgentError.invalidRequest
        }
        let bytes = Array(data)
        var names: [Set<String>] = []
        var depth = 0
        var i = 0
        while i < bytes.count {
            switch bytes[i] {
            case 123, 91: // { [
                if bytes[i] == 123 { names.append([]) }
                depth += 1
                guard depth <= 24 else { throw AgentError.invalidRequest }
            case 125, 93: // } ]
                if bytes[i] == 125, names.popLast() == nil { throw AgentError.invalidRequest }
                depth -= 1
                guard depth >= 0 else { throw AgentError.invalidRequest }
            case 34: // Quoted text. Decode escapes in names before comparing.
                let start = i
                i += 1
                while i < bytes.count, bytes[i] != 34 {
                    if bytes[i] == 92 { i += 1 }
                    i += 1
                }
                guard i < bytes.count else { throw AgentError.invalidRequest }
                if next(bytes, i + 1) == 58 {
                    guard let name = try? JSONDecoder().decode(String.self, from: Data(bytes[start...i])),
                          !names.isEmpty, names[names.count - 1].insert(name).inserted else {
                        throw AgentError.invalidRequest
                    }
                }
            case 44 where [125, 93].contains(next(bytes, i + 1)):
                throw AgentError.invalidRequest
            case 0:
                // Do not let JSONSerialization auto-detect another encoding.
                throw AgentError.invalidRequest
            default: break
            }
            i += 1
        }
        guard let value = try? JSONSerialization.jsonObject(with: data) as? Object else {
            throw AgentError.invalidRequest
        }
        return value
    }

    private static func next(_ bytes: [UInt8], _ offset: Int) -> UInt8 {
        var i = offset
        while i < bytes.count, [9, 10, 13, 32].contains(bytes[i]) { i += 1 }
        return i < bytes.count ? bytes[i] : 0
    }

    static func encode(_ object: Any) throws -> String {
        let data = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes])
        return String(decoding: data, as: UTF8.self)
    }

    static func number(_ value: Any?) -> Double? {
        guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
              number.doubleValue.isFinite else { return nil }
        return number.doubleValue
    }

    static func identifier(_ value: Any?) throws -> String {
        guard let name = value as? String, (1...64).contains(name.utf8.count),
              name.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0)
                  || (97...122).contains($0) || [45, 46, 95].contains($0) }) else {
            throw AgentError.invalidRequest
        }
        return name
    }
}

/// A deliberately small JSON Schema subset. Reject unsupported constraints
/// when registering the tool so an app can never mistake them for enforced rules.
indirect enum Parameter: Sendable {
    case object([String: Parameter], Set<String>)
    case array(Parameter, ClosedRange<Int>)
    case string(ClosedRange<Int>)
    case number(integer: Bool, range: ClosedRange<Double>)
    case boolean, null
    case alternatives([Parameter])
    case choices([String], Parameter)

    private static func countRange(_ spec: Object, _ min: String, _ max: String) throws -> ClosedRange<Int> {
        guard let lower = AgentJSON.number(spec[min] ?? 0).flatMap(Int.init(exactly:)),
              let upper = AgentJSON.number(spec[max] ?? 131_072).flatMap(Int.init(exactly:)),
              lower >= 0, upper >= lower else { throw AgentError.invalidRequest }
        return lower...upper
    }

    static func parse(_ spec: Object) throws -> Self {
        var spec = spec
        if let description = spec.removeValue(forKey: "description"), !(description is String) {
            throw AgentError.invalidRequest
        }
        if let choices = spec.removeValue(forKey: "enum") {
            guard let values = choices as? [String], !values.isEmpty else { throw AgentError.invalidRequest }
            return .choices(values, try parse(spec))
        }
        if let types = spec["type"] as? [String] {
            guard (1...7).contains(types.count), Set(types).count == types.count else {
                throw AgentError.invalidRequest
            }
            return .alternatives(try types.map { type in
                var alternative = spec
                alternative["type"] = type
                return try parse(alternative)
            })
        }
        switch spec["type"] as? String {
        case "object":
            guard spec.hasOnly("type", "properties", "required", "additionalProperties"),
                  let properties = (spec["properties"] ?? Object()) as? [String: Object],
                  let required = (spec["required"] ?? [String]()) as? [String],
                  Set(required).isSubset(of: properties.keys),
                  let extra = (spec["additionalProperties"] ?? false) as? NSNumber,
                  CFGetTypeID(extra) == CFBooleanGetTypeID(), !extra.boolValue else {
                throw AgentError.invalidRequest
            }
            return .object(try properties.mapValues(parse), Set(required))
        case "array":
            guard spec.hasOnly("type", "items", "minItems", "maxItems"),
                  let item = spec["items"] as? Object else { throw AgentError.invalidRequest }
            return .array(try parse(item), try countRange(spec, "minItems", "maxItems"))
        case "string" where spec.hasOnly("type", "minLength", "maxLength"):
            return .string(try countRange(spec, "minLength", "maxLength"))
        case "number", "integer":
            guard spec.hasOnly("type", "minimum", "maximum"),
                  let low = AgentJSON.number(spec["minimum"] ?? -Double.greatestFiniteMagnitude),
                  let high = AgentJSON.number(spec["maximum"] ?? Double.greatestFiniteMagnitude),
                  low <= high else { throw AgentError.invalidRequest }
            return .number(integer: spec["type"] as? String == "integer", range: low...high)
        case "boolean" where spec.count == 1: return .boolean
        case "null" where spec.count == 1: return .null
        default: throw AgentError.invalidRequest
        }
    }

    func accepts(_ value: Any) -> Bool {
        switch self {
        case let .object(properties, required):
            guard let args = value as? Object, required.isSubset(of: args.keys) else { return false }
            return args.allSatisfy { properties[$0.key]?.accepts($0.value) == true }
        case let .array(item, range):
            guard let array = value as? [Any], range.contains(array.count) else { return false }
            return array.allSatisfy(item.accepts)
        case let .string(range):
            guard let text = value as? String else { return false }
            return range.contains(text.unicodeScalars.count)
        case let .number(integer, range):
            guard let number = AgentJSON.number(value), range.contains(number) else { return false }
            return !integer || (abs(number) <= 9_007_199_254_740_991 && number.rounded() == number)
        case .boolean:
            guard let number = value as? NSNumber else { return false }
            return CFGetTypeID(number) == CFBooleanGetTypeID()
        case .null: return value is NSNull
        case let .alternatives(types): return types.contains { $0.accepts(value) }
        case let .choices(options, type):
            guard let text = value as? String, options.contains(text) else { return false }
            return type.accepts(text)
        }
    }
}
