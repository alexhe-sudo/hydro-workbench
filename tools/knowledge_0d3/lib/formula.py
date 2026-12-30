"""Safe arithmetic formula proofreading for imported standards metadata."""

import ast
import math

_ALLOWED_FUNCTIONS = {
    "sqrt": (math.sqrt, 1),
    "abs": (abs, 1),
    "min": (min, 2),
    "max": (max, 2),
}


class FormulaError(ValueError):
    pass


def _eval_node(node, variables):
    if isinstance(node, ast.Expression):
        return _eval_node(node.body, variables)
    if isinstance(node, ast.Constant):
        if isinstance(node.value, bool) or not isinstance(
            node.value, (int, float)
        ):
            raise FormulaError("only numeric literals are allowed")
        return float(node.value)
    if isinstance(node, ast.Name):
        if node.id not in variables:
            raise FormulaError(f"unknown variable {node.id!r}")
        return float(variables[node.id])
    if isinstance(node, ast.UnaryOp):
        operand = _eval_node(node.operand, variables)
        if isinstance(node.op, ast.UAdd):
            return operand
        if isinstance(node.op, ast.USub):
            return -operand
        raise FormulaError("unsupported unary operator")
    if isinstance(node, ast.BinOp):
        left = _eval_node(node.left, variables)
        right = _eval_node(node.right, variables)
        if isinstance(node.op, ast.Add):
            return left + right
        if isinstance(node.op, ast.Sub):
            return left - right
        if isinstance(node.op, ast.Mult):
            return left * right
        if isinstance(node.op, ast.Div):
            if right == 0:
                raise FormulaError("division by zero")
            return left / right
        if isinstance(node.op, ast.Pow):
            if abs(right) > 64:
                raise FormulaError("exponent out of range")
            return left**right
        raise FormulaError("unsupported binary operator")
    if isinstance(node, ast.Call):
        if not isinstance(node.func, ast.Name):
            raise FormulaError("only direct function calls are allowed")
        spec = _ALLOWED_FUNCTIONS.get(node.func.id)
        if spec is None:
            raise FormulaError(f"function {node.func.id!r} is not allowed")
        if node.keywords:
            raise FormulaError("keyword arguments are not allowed")
        function, arity = spec
        if len(node.args) != arity:
            raise FormulaError(
                f"function {node.func.id} expects {arity} arguments"
            )
        args = [_eval_node(arg, variables) for arg in node.args]
        return float(function(*args))
    raise FormulaError(f"unsupported expression node {type(node).__name__}")


def evaluate_formula(expression, variables=None):
    if not isinstance(expression, str) or not expression.strip():
        raise FormulaError("formula expression must not be empty")
    if len(expression) > 512:
        raise FormulaError("formula expression is too long")
    try:
        tree = ast.parse(expression.strip(), mode="eval")
    except SyntaxError as error:
        raise FormulaError(f"invalid formula syntax: {error.msg}") from error
    result = _eval_node(tree, variables or {})
    if not math.isfinite(result):
        raise FormulaError("formula result is not finite")
    return result


def check_formula(expression, expected, tolerance=0.0, variables=None):
    actual = evaluate_formula(expression, variables)
    if not isinstance(expected, (int, float)) or isinstance(expected, bool):
        raise FormulaError("expected value must be numeric")
    expected_value = float(expected)
    tolerance_value = float(tolerance)
    if not math.isfinite(expected_value) or not math.isfinite(tolerance_value):
        raise FormulaError("expected value and tolerance must be finite")
    if tolerance_value < 0:
        raise FormulaError("tolerance must be non-negative")
    delta = abs(actual - expected_value)
    ok = delta <= tolerance_value + 1e-12
    return {
        "ok": ok,
        "expression": expression,
        "expected": expected_value,
        "actual": actual,
        "delta": delta,
        "tolerance": tolerance_value,
    }
