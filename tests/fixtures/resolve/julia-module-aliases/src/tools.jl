module Tools
import ..Shop as SH
import ..Shop
const JF = Shop
const ALL =
    (SH.Plain(), SH.Plain(2)) # = plain plain1
const AL2 = JF.Plain(2) # = plain1
f1() = JF.sell(1) # = sell
f2() = SH.sell(1) # = sell
f3() = Shop.sell(1) # = sell
f4() = (JF.Plain(), 1) # = plain
end
module Other
sell(a::Int) = 2
struct Plain end
end
