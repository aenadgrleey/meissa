import AppKit
import Foundation

let dir = CommandLine.arguments[1]
let raw = try String(contentsOfFile:dir+"/events.jsonl",encoding:.utf8)
let events = try raw.split(separator:"\n").map{try JSONSerialization.jsonObject(with:Data($0.utf8)) as! [String:Any]}
func event(_ key:String) -> [String:Any] {events.first{$0["event"] as? String == key}!}
func stamp(_ key:String) -> Double {(event(key)["ms"] as! Double)/1000}
let turns = events.filter{$0["event"] as? String == "turn"}
let plain = event("voice.code")["source"] as! String
let spawn = stamp("spawn"), done = stamp("done")
let voice = try Data(contentsOf:URL(fileURLWithPath:dir+"/audio.pcm"))
let samples = voice.withUnsafeBytes{Array($0.bindMemory(to:Int16.self))}
let duration = Double(samples.count)/24000
let w=1600,h=900
let cg = CGContext(data:nil,width:w,height:h,bitsPerComponent:8,bytesPerRow:w*4,space:CGColorSpaceCreateDeviceRGB(),bitmapInfo:CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)!
cg.translateBy(x:0,y:CGFloat(h));cg.scaleBy(x:1,y:-1)
NSGraphicsContext.current = NSGraphicsContext(cgContext:cg,flipped:true)
func color(_ hex:Int, _ a:Double=1)->NSColor {
  NSColor(srgbRed:Double(hex>>16)/255,green:Double((hex>>8)&255)/255,blue:Double(hex&255)/255,alpha:a)
}
let bg=0x0C1019, panel=0x151C29, border=0x2A3549, white=0xF5F7FA, sub=0xA1B3CB, mint=0x65E5BD, blue=0x94B8FF, lilac=0xCCA7FF
func rect(_ x:Double,_ y:Double,_ width:Double,_ height:Double,_ r:Double,_ col:Int,_ alpha:Double=1){
  let p=NSBezierPath(roundedRect:NSRect(x:x,y:y,width:width,height:height),xRadius:r,yRadius:r)
  color(col,alpha).setFill();p.fill()
}
func card(_ x:Double,_ y:Double,_ width:Double,_ height:Double){
  rect(x,y,width,height,24,border);rect(x+1.5,y+1.5,width-3,height-3,23,panel)
}
@discardableResult func label(_ text:String,_ x:Double,_ y:Double,_ size:Double,_ col:Int=0xF5F7FA,_ weight:NSFont.Weight = .regular,_ mono:Bool=false,_ align:Double=0) -> Double {
  let font=mono ? NSFont.monospacedSystemFont(ofSize:size,weight:weight) : NSFont.systemFont(ofSize:size,weight:weight)
  let s=NSAttributedString(string:text,attributes:[.font:font,.foregroundColor:color(col)])
  let width=s.size().width
  s.draw(at:NSPoint(x:x-width*align,y:y))
  return width
}
func lines(_ s:String,_ maxChars:Int)->[String] {
  var arr=[String](), current=""
  for word in s.split(separator:" ") {
    if current.count + word.count + 1 > maxChars {arr.append(current);current=""}
    current += (current.isEmpty ? "" : " ")+word
  }
  arr.append(current)
  return arr
}
func wave(_ time:Double,_ col:Int) {
  for n in 0..<37 {
    let pos = Int(time*24000)+(n-18)*530
    let l=max(0,pos),r=min(samples.count,pos+530)
    var power=0.0
    if r>l { for j in l..<r {let v=Double(samples[j])/32768;power+=v*v} }
    let ht=5+min(91,190*pow(power/530,0.31))*(0.4+0.6*sin(Double(n)*Double.pi/36))
    rect(1212+Double(n)*8,221-ht/2,5,ht,2.5,col,n<=18 ? 1 : 0.55)
  }
}
func js(_ line:String,_ x:Double,_ y:Double,_ quoted:Bool=false){
  var start=x, quote=quoted, token=""
  func flush(){
    if token.isEmpty {return}
    let c = quote ? mint : ["const","await"].contains(token) ? lilac : ["spawn","openChat","find","openSettings"].contains(token) ? blue:white
    start += label(token,start,y,22,c,.medium,true);token=""
  }
  for ch in line {
    if ch=="\"" {
      if quote {token.append(ch);flush();quote=false} else {flush();quote=true;token.append(ch)}
    } else if quote || ch.isLetter {token.append(ch)} else {flush();token.append(ch);flush()}
  }
  flush()
}
func frame(_ time:Double) {
  let executing=time>=spawn, finished=time>=done
  let speaking=time>=spawn
  let col=speaking ? mint:blue
  rect(0,0,1600,900,0,bg)
  for (i,v) in [13,29,44,24,35,15].enumerated(){rect(57+Double(i)*8,57-Double(v)/2,5,Double(v),3,mint)}
  label("Meisa",120,33,36,white,.bold)
  rect(246,42,2,31,0,border)
  label("Голосовой режим",272,40,27,sub,.medium)
  label("ПОВТОР ПРОГОНА     /     GEMINI 4 LIVE",1543,45,19,sub,.medium,true,1)
  card(56,107,1488,211)
  rect(88,138,12,12,6,col)
  label(!speaking ? "Запрос · синтез речи" : finished ? "Meisa · ответ по результату мока" : "Meisa · подтверждение",113,128,23,col,.semibold)
  let caption = !speaking ? event("case")["phrase"] as! String : turns[finished ? 1:0]["output"] as! String
  let wrapped=lines(caption,speaking ? 39 : 53)
  for (i,line) in wrapped.enumerated(){label(line,88,225-Double(wrapped.count)*20+Double(i)*40,31,white,.medium)}
  wave(time,col)
  card(56,339,465,453)
  label("Чаты",86,366,28,white,.semibold)
  label("ТЕСТОВЫЙ UI",490,375,16,sub,.medium,true,1)
  for (i,name) in ["Дима","Дина"].enumerated(){
    let y=421+Double(i)*79,sel=executing && i==0
    if sel {rect(76,y-6,425,72,14,0x213C3D)}
    rect(91,y+3,52,52,26,i==0 ? 0x2C415E:0x37334B)
    label("Д",117,y+12,25,i==0 ? blue:lilac,.semibold,false,0.5)
    label(name,161,y+11,26,white,.medium)
    if sel {label("Открыт",481,y+16,20,mint,.medium,false,1)}
  }
  rect(86,587,405,1,0,border)
  label("Субагент · мок",86,611,21,sub,.medium)
  label(finished ? "Результат получен":executing ? "Задача принята":"Нет активных задач",86,650,28,finished ? mint:white,.semibold)
  if executing {
    let p=min(1,(time-spawn)/(done-spawn))
    rect(87,704,402,6,3,border)
    rect(87,704,402*p,6,3,mint)
    label(finished ? "Пятница, Омск" : "Ожидание результата",86,730,23,finished ? mint:sub,.medium)
  }
  card(542,339,1002,453)
  label(executing ? "Скрипт Gemini" : "Доступные методы SDK",574,366,28,white,.semibold)
  label("TOOL   /   code",1511,373,19,blue,.medium,true,1)
  rect(574,419,937,1,0,border)
  if !executing {
    let methods=["meisa.chats.find(name)","meisa.ui.openChat(chatId)","meisa.ui.openSettings()","meisa.agents.spawn({ harness, task, context })"]
    for (i,m) in methods.enumerated(){
      let y=453+Double(i)*54
      label(String(format:"%02d",i+1),576,y,21,sub,.regular,true)
      js(m,633,y)
    }
    label("Модель получает сигнатуры без примера кода.",575,730,23,sub)
  } else {
    var y=438.0
    for (i,line) in plain.components(separatedBy:"\n").enumerated(){
      label(String(i+1),580,y,21,sub,.regular,true)
      if line.count>63 {
        let first=String(line.prefix(60))
        let idx=first.lastIndex(of:" ")!
        let n=first.distance(from:first.startIndex,to:idx)
        js(String(line.prefix(n)),620,y)
        y+=33
        js("        "+String(line.dropFirst(n+1)),620,y,true)
      } else {js(line,620,y)}
      y+=33
    }
    label("Выполнено с первой попытки",575,736,22,mint,.medium)
    label("1 вызов code",1510,737,20,sub,.medium,true,1)
  }
  let milestones=[(0.0,"Запрос"),(spawn,"Запуск задачи"),(done,"Результат")]
  for (index,item) in milestones.enumerated(){
    let x=[57.0,495.0,1050.0][index]
    let active=time>=item.0 && (index==2 || time<milestones[index+1].0)
    label("0"+String(index+1),x,818,20,active ? mint:sub,.medium,true)
    label(item.1,x+40,814,23,active ? white:sub,.semibold)
  }
  label(String(format:"00:%02d  /  00:%02d",Int(time),Int(duration)),1542,817,20,sub,.medium,true,1)
  rect(57,861,1485,5,2.5,border)
  rect(57,861,1485*time/duration,5,2.5,mint)
}
let preview=CommandLine.arguments.count>2
let dest=FileHandle.standardOutput
for n in (preview ? [96,284,414] : Array(0..<Int(duration*24))) {
  try autoreleasepool {
    frame(Double(n)/24)
    if preview {
      let bitmap=NSBitmapImageRep(cgImage:cg.makeImage()!)
      try bitmap.representation(using:.png,properties:[:])!.write(to:URL(fileURLWithPath:dir+"/frame-\(n).png"))
    } else {
      dest.write(Data(bytesNoCopy:cg.data!,count:w*h*4,deallocator:.none))
    }
  }
}
